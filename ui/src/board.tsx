import { A, useNavigate, useParams } from "@solidjs/router";
import { createMemo, createSignal, For, Show } from "solid-js";
import { all, call, type Board, type Column, type Delivery, type Ticket } from "./api";
import { live } from "./live";
import { attempt, Avatar, Dialog, Failure, sayDelivery, useSession } from "./shared";

export function BoardPage() {
  const params = useParams<{ id: string }>();
  const { me } = useSession();
  const board = live(() => params.id, (id) => call<Board>("board.view", { board: id }), (c) => c.type === "board" && String(c.board_id) === params.id);
  const tickets = live(() => params.id, (id) => all<Ticket>("ticket.list", { board: id }), (c) => c.type === "ticket" && String(c.board_id) === params.id);
  const [creating, setCreating] = createSignal(false);
  const [dragged, setDragged] = createSignal<Ticket>();
  const [target, setTarget] = createSignal<{ column: number; index: number }>();
  const [spoken, setSpoken] = createSignal("");
  const mayManage = () => me().admin || board.value()?.created_by === me().username;

  const columns = () => board.value()?.columns ?? [];
  const inColumn = createMemo(() => {
    const map = new Map<number, Ticket[]>(columns().map((c) => [c.id, []]));
    for (const t of tickets.value() ?? []) map.get(t.column_id)?.push(t);
    for (const list of map.values()) list.sort((a, b) => a.position - b.position);
    return map;
  });

  /** Move at once on screen, then for real; a failure puts everything back. */
  const move = async (ticket: Ticket, column: Column, index: number) => {
    const siblings = inColumn().get(column.id)!.filter((t) => t.id !== ticket.id);
    const position = Math.max(0, Math.min(index, siblings.length));
    if (column.id === ticket.column_id && position === ticket.position) return;
    const order = siblings.toSpliced(position, 0, ticket);
    tickets.set((now) => now!.map((t) => {
      const at = order.findIndex((o) => o.id === t.id);
      return at < 0 ? t : { ...t, position: at, column_id: column.id, column: column.name };
    }));
    setSpoken(`Moved ${ticket.title} to ${column.name}, position ${position + 1} of ${order.length}`);
    if (!(await attempt(() => call("ticket.move", { id: ticket.id, column: String(column.id), position })))) await tickets.refresh();
  };

  /** Arrow keys with Shift move the focused card, which keeps its focus. */
  const nudge = async (e: KeyboardEvent, ticket: Ticket) => {
    const sideways = { ArrowLeft: -1, ArrowRight: 1 }[e.key];
    const along = { ArrowUp: -1, ArrowDown: 1 }[e.key];
    if (!e.shiftKey || !(sideways || along)) return;
    e.preventDefault();
    const at = columns().findIndex((c) => c.id === ticket.column_id);
    const column = columns()[at + (sideways ?? 0)];
    if (!column) return;
    const done = move(ticket, column, ticket.position + (along ?? 0));
    document.getElementById(`t${ticket.id}`)?.focus();
    await done;
  };

  const over = (e: DragEvent, column: Column) => {
    if (!dragged()) return;
    e.preventDefault();
    const cards = [...(e.currentTarget as HTMLElement).querySelectorAll<HTMLElement>(".card:not(.dragged)")];
    const index = cards.findIndex((c) => { const box = c.getBoundingClientRect(); return e.clientY < box.top + box.height / 2; });
    setTarget({ column: column.id, index: index < 0 ? cards.length : index });
  };
  const drop = (e: DragEvent, column: Column) => {
    e.preventDefault();
    const [ticket, at] = [dragged(), target()];
    setDragged(undefined);
    setTarget(undefined);
    if (ticket && at) void move(ticket, column, at.index);
  };

  return (
    <Show when={!board.error()} fallback={<Failure error={board.error()!} what="board" retry={board.refresh} />}>
      <header class="bar">
        <h1>{board.value()?.name}</h1>
        <p>{board.value()?.description}</p>
        <button class="primary" onClick={() => setCreating(true)}>New ticket</button>
      </header>
      <p class="sr" aria-live="assertive">{spoken()}</p>
      <div class="board">
        <For each={columns()}>
          {(column) => {
            const cards = () => inColumn().get(column.id) ?? [];
            const marker = (i: number) => target()?.column === column.id && target()!.index === cards().slice(0, i).filter((t) => t.id !== dragged()?.id).length && cards()[i]?.id !== dragged()?.id;
            return (
              <section class="column" aria-label={column.name} classList={{ target: target()?.column === column.id }} onDragOver={(e) => over(e, column)} onDrop={(e) => drop(e, column)}
                onDragLeave={(e) => !e.currentTarget.contains(e.relatedTarget as Node) && setTarget(undefined)}>
                <h2>{column.name} <span>{cards().length}</span></h2>
                <ul>
                  <For each={cards()}>
                    {(ticket, i) => (
                      <li>
                        <Show when={marker(i())}><div class="slot" /></Show>
                        <article class="card" classList={{ dragged: dragged()?.id === ticket.id }} draggable="true"
                          onDragStart={(e) => { e.dataTransfer!.effectAllowed = "move"; e.dataTransfer!.setData("text/plain", `#${ticket.id}`); setDragged(ticket); }}
                          onDragEnd={() => { setDragged(undefined); setTarget(undefined); }}>
                          <A id={`t${ticket.id}`} href={`/t/${ticket.id}`} draggable={false} onKeyDown={(e) => nudge(e, ticket)} aria-describedby="move-help">{ticket.title}</A>
                          <footer>
                            <span class="number">#{ticket.id}</span>
                            <Show when={ticket.comment_count}><span title="Comments">{ticket.comment_count} {ticket.comment_count === 1 ? "comment" : "comments"}</span></Show>
                            <select aria-label={`Move ${ticket.title} to a column`} onChange={(e) => {
                              const to = columns().find((c) => String(c.id) === e.currentTarget.value)!;
                              void move(ticket, to, Infinity);
                            }}>
                              <For each={columns()}>{(c) => <option value={c.id} selected={c.id === column.id}>{c.id === column.id ? "Move" : c.name}</option>}</For>
                            </select>
                            <Show when={ticket.assignee}>{(name) => <span class="holder" title={`Assigned to ${name()}`}><Avatar name={name()} /></span>}</Show>
                          </footer>
                        </article>
                      </li>
                    )}
                  </For>
                  <Show when={marker(cards().length)}><li><div class="slot" /></li></Show>
                  <Show when={tickets.value() && !cards().length && !marker(0)}><li class="column-empty">No tickets</li></Show>
                </ul>
              </section>
            );
          }}
        </For>
        <Show when={mayManage() && board.value()}><AddColumn board={board.value()!} /></Show>
      </div>
      <p class="keys" id="move-help">Drag a card to move it, or focus one and press Shift with an arrow key.</p>
      <Show when={creating()}><NewTicket board={board.value()} onClose={() => setCreating(false)} onCreated={() => {}} /></Show>
    </Show>
  );
}

function AddColumn(props: { board: Board }) {
  const [open, setOpen] = createSignal(false);
  return (
    <Show when={open()} fallback={<button class="add-column" onClick={() => setOpen(true)}>Add column</button>}>
      <form class="add-column" onSubmit={async (e) => {
        e.preventDefault();
        const name = String(new FormData(e.currentTarget).get("name"));
        if (await attempt(() => call("column.create", { board: String(props.board.id), name }))) setOpen(false);
      }}>
        <input name="name" aria-label="Column name" placeholder="Column name" required ref={(e) => queueMicrotask(() => e.focus())} onKeyDown={(e) => e.key === "Escape" && setOpen(false)} />
        <button class="primary">Add</button>
      </form>
    </Show>
  );
}

/** Used from a board, and from a channel to move a discussion to a ticket. */
export function NewTicket(props: { board?: Board; title?: string; description?: string; onClose: () => void; onCreated: (t: Ticket) => unknown }) {
  const { users } = useSession();
  const navigate = useNavigate();
  const boards = live(() => 1, () => all<Board>("board.list"), () => false);
  return (
    <Dialog title="New ticket" onClose={props.onClose}>
      <Show when={props.board || boards.value()?.length !== 0} fallback={<p>There is no board yet. <button class="link" onClick={() => navigate("/boards")}>Create one</button></p>}>
        <form class="stack" onSubmit={async (e) => {
          e.preventDefault();
          const form = new FormData(e.currentTarget);
          const text = (name: string) => String(form.get(name) ?? "") || null;
          const made = await attempt(() => call<Ticket & Delivery>("ticket.create", {
            board: String(props.board?.id ?? form.get("board")), title: text("title"), description: text("description"), assign: text("assign"),
          }));
          if (!made) return;
          sayDelivery(made);
          // First, because closing discards what the callback refers to.
          await props.onCreated(made);
          props.onClose();
        }}>
          <label>Title<input name="title" required maxLength={200} value={props.title ?? ""} ref={(e) => queueMicrotask(() => e.focus())} /></label>
          <label>Description<textarea name="description" rows="6" placeholder="Markdown. @name notifies somebody.">{props.description}</textarea></label>
          <div class="row">
            <Show when={!props.board}><label>Board<select name="board"><For each={boards.value()}>{(b) => <option value={b.id}>{b.name}</option>}</For></select></label></Show>
            <label>Assign to<select name="assign"><option value="">Nobody yet</option><For each={users().filter((u) => !u.suspended)}>{(u) => <option>{u.username}</option>}</For></select></label>
          </div>
          <button class="primary">Create ticket</button>
        </form>
      </Show>
    </Dialog>
  );
}
