import { A, useNavigate, useParams } from "@solidjs/router";
import { createMemo, createSignal, For, Show } from "solid-js";
import { all, call, type Board, type Column, type Delivery, type Ticket } from "./api";
import { live } from "./live";
import { TagField, useTagFilter } from "./tags";
import { ArchivedNote, attempt, Avatar, Dialog, Failure, Menu, say, sayDelivery, useSession, type Archived } from "./shared";

export function BoardPage() {
  const params = useParams<{ id: string }>();
  const { me } = useSession();
  const navigate = useNavigate();
  const board = live(() => params.id, (id) => call<Board>("board.view", { board: id }), (c) => (c.type === "board" || c.type === "ticket") && String(c.board_id) === params.id);
  const tickets = live(() => params.id, (id) => all<Ticket>("ticket.list", { board: id }), (c) => c.type === "ticket" && String(c.board_id) === params.id);
  const [creating, setCreating] = createSignal(false);
  const [asking, setAsking] = createSignal<{ to: "edit" | "delete"; column: number } | { to: "add"; column?: undefined }>();
  const asked = (to: "edit" | "delete") => (asking()?.to === to ? columns().find((c) => c.id === asking()!.column) : undefined);
  const [lifted, setLifted] = createSignal<Column>();
  const [gap, setGap] = createSignal<number>();
  const [dragged, setDragged] = createSignal<Ticket>();
  const [target, setTarget] = createSignal<{ column: number; index: number }>();
  const [spoken, setSpoken] = createSignal("");
  const fixed = () => !!board.value()?.archived_at;
  const mayRestore = () => me().admin || board.value()?.created_by === me().username;
  const mayManage = () => mayRestore() && !fixed();
  const note = (): Archived | undefined => (fixed() ? { what: "board", at: board.value()!.archived_at!, restore: mayRestore() ? () => put("restore") : undefined } : undefined);
  const put = (verb: "archive" | "restore") => attempt(async () => {
    await call(`board.${verb}`, { board: params.id });
    await Promise.all([board.refresh(), tickets.refresh()]);
  });

  const columns = () => board.value()?.columns ?? [];
  const inColumn = createMemo(() => {
    const map = new Map<number, Ticket[]>(columns().map((c) => [c.id, []]));
    for (const t of tickets.value() ?? []) map.get(t.column_id)?.push(t);
    for (const list of map.values()) list.sort((a, b) => a.position - b.position);
    return map;
  });

  const filter = useTagFilter();
  const matches = (t: Ticket) => filter.chosen().every((tag) => t.tags.includes(tag));
  const visible = (column: number) => (inColumn().get(column) ?? []).filter(matches);
  const found = () => (tickets.value() ?? []).filter(matches).length;

  /**
   * Move at once on screen, then for real; a failure puts everything back. `index` counts the
   * cards on screen, so past a filter it means next to the neighbours one can see.
   */
  const move = async (ticket: Ticket, column: Column, index: number) => {
    const siblings = inColumn().get(column.id)!.filter((t) => t.id !== ticket.id);
    const seen = siblings.filter(matches);
    const place = Math.max(0, Math.min(index, seen.length));
    // Back where it was, as far as one can see: leave the hidden cards alone too.
    if (column.id === ticket.column_id && visible(column.id)[place]?.id === ticket.id) return;
    const position = index === Infinity || !seen.length ? siblings.length : place < seen.length ? siblings.indexOf(seen[place]!) : siblings.indexOf(seen.at(-1)!) + 1;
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
    if (!e.shiftKey || !(sideways || along) || fixed()) return;
    e.preventDefault();
    const at = columns().findIndex((c) => c.id === ticket.column_id);
    const column = columns()[at + (sideways ?? 0)];
    if (!column) return;
    const done = move(ticket, column, visible(ticket.column_id).findIndex((t) => t.id === ticket.id) + (along ?? 0));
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

  /** `index` counts the other columns, like a card's position. */
  const moveColumn = async (column: Column, index: number) => {
    const others = columns().filter((c) => c.id !== column.id);
    if (index < 0 || index > others.length || columns()[index]?.id === column.id) return;
    const order = others.toSpliced(index, 0, column);
    board.set((now) => ({ ...now!, columns: order.map((c, position) => ({ ...now!.columns.find((o) => o.id === c.id)!, position })) }));
    setSpoken(`Moved ${column.name} to position ${index + 1} of ${order.length}`);
    if (!(await attempt(() => call("column.move", { id: column.id, position: index })))) await board.refresh();
  };
  const stepColumn = (column: Column, step: number) => {
    const done = moveColumn(column, columns().findIndex((c) => c.id === column.id) + step);
    document.querySelector<HTMLElement>(`#c${column.id} summary`)?.focus();
    return done;
  };
  const overBoard = (e: DragEvent) => {
    if (!lifted()) return;
    e.preventDefault();
    const boxes = [...(e.currentTarget as HTMLElement).querySelectorAll(".column:not(.lifted)")].map((c) => c.getBoundingClientRect());
    const index = boxes.findIndex((box) => e.clientX < box.left + box.width / 2);
    setGap(index < 0 ? boxes.length : index);
  };
  const dropColumn = (e: DragEvent) => {
    const [column, at] = [lifted(), gap()];
    if (!column) return;
    e.preventDefault();
    setLifted(undefined);
    setGap(undefined);
    if (at !== undefined) void moveColumn(column, at);
  };
  /** Which edge of a column shows where the lifted one would land. */
  const edge = (column: Column) => {
    const [held, at] = [lifted(), gap()];
    if (!held || at === undefined || columns()[at]?.id === held.id) return;
    const others = columns().filter((c) => c.id !== held.id);
    return others[at]?.id === column.id ? "before" : at === others.length && others.at(-1)?.id === column.id ? "after" : undefined;
  };

  return (
    <Show when={!board.error()} fallback={<Failure error={board.error()!} what="board" retry={board.refresh} />}>
      <header class="bar">
        <h1>{board.value()?.name}</h1>
        <p>{board.value()?.description}</p>
        <Show when={!fixed()}><button class="primary" onClick={() => setCreating(true)}>New ticket</button></Show>
        <Menu label="More actions">
          <button onClick={() => navigate(`/tickets?board=${params.id}&archived=1`)}>Archived tickets</button>
          <Show when={mayManage()}><button onClick={() => put("archive")}>Archive board</button></Show>
        </Menu>
      </header>
      <Show when={note()}>{(n) => <ArchivedNote {...n()} />}</Show>
      <Show when={tickets.value()?.some((t) => t.tags.length) || filter.chosen().length}>
        <div class="filter-bar">
          <TagField label="Filter by tag" board={params.id} chosen={filter.chosen()} onChange={filter.choose} />
          <Show when={filter.chosen().length}>
            <span role="status">{found()} of {tickets.value()?.length ?? 0} tickets</span>
            <A href={`/tickets?tags=${encodeURIComponent(filter.chosen().join(","))}`}>Look on all boards</A>
          </Show>
        </div>
      </Show>
      <p class="sr" aria-live="assertive">{spoken()}</p>
      <div class="board" onDragOver={overBoard} onDrop={dropColumn} onDragLeave={(e) => !e.currentTarget.contains(e.relatedTarget as Node) && setGap(undefined)}>
        <For each={columns()}>
          {(column) => {
            const cards = createMemo(() => visible(column.id));
            const marker = (i: number) => target()?.column === column.id && target()!.index === cards().slice(0, i).filter((t) => t.id !== dragged()?.id).length && cards()[i]?.id !== dragged()?.id;
            return (
              <section class="column" aria-label={column.name} id={`c${column.id}`} classList={{ target: target()?.column === column.id, lifted: lifted()?.id === column.id, before: edge(column) === "before", after: edge(column) === "after" }} onDragOver={(e) => over(e, column)} onDrop={(e) => drop(e, column)}
                onDragLeave={(e) => !e.currentTarget.contains(e.relatedTarget as Node) && setTarget(undefined)}>
                <header draggable={mayManage()} onDragEnd={() => { setLifted(undefined); setGap(undefined); }} onDragStart={(e) => {
                  const box = e.currentTarget.parentElement!.getBoundingClientRect();
                  e.dataTransfer!.effectAllowed = "move";
                  e.dataTransfer!.setData("text/plain", column.name);
                  e.dataTransfer!.setDragImage(e.currentTarget.parentElement!, e.clientX - box.left, e.clientY - box.top);
                  setLifted(column);
                }}>
                  <h2>{column.name} <span>{cards().length}</span></h2>
                  <Show when={mayManage()}>
                    <div onKeyDown={(e) => {
                      const step = { ArrowLeft: -1, ArrowRight: 1 }[e.key];
                      if (!e.shiftKey || !step) return;
                      e.preventDefault();
                      void stepColumn(column, step);
                    }}>
                      <Menu label={`Change ${column.name}`}>
                        <button onClick={() => setAsking({ to: "edit", column: column.id })}>Edit</button>
                        <button disabled={column.id === columns()[0]?.id} onClick={() => stepColumn(column, -1)}>Move left</button>
                        <button disabled={column.id === columns().at(-1)?.id} onClick={() => stepColumn(column, 1)}>Move right</button>
                        <button class="danger" disabled={columns().length < 2} title={columns().length < 2 ? "A board needs at least one column" : undefined} onClick={() => setAsking({ to: "delete", column: column.id })}>Delete</button>
                      </Menu>
                    </div>
                  </Show>
                  <Show when={column.description}><p>{column.description}</p></Show>
                </header>
                <ul>
                  <For each={cards()}>
                    {(ticket, i) => (
                      <li>
                        <Show when={marker(i())}><div class="slot" /></Show>
                        <article class="card" classList={{ dragged: dragged()?.id === ticket.id }} draggable={!fixed()}
                          onDragStart={(e) => { e.dataTransfer!.effectAllowed = "move"; e.dataTransfer!.setData("text/plain", `#${ticket.id}`); setDragged(ticket); }}
                          onDragEnd={() => { setDragged(undefined); setTarget(undefined); }}>
                          <A id={`t${ticket.id}`} href={`/t/${ticket.id}`} draggable={false} onKeyDown={(e) => nudge(e, ticket)} aria-describedby="move-help">{ticket.title}</A>
                          <Show when={ticket.tags.length}>
                            <p class="tags"><For each={ticket.tags}>{(tag) => <button class="tag" aria-pressed={filter.chosen().includes(tag)} title={filter.chosen().includes(tag) ? "Stop filtering by this tag" : "Show only tickets with this tag"} onClick={() => filter.toggle(tag)}>{tag}</button>}</For></p>
                          </Show>
                          <footer>
                            <span class="number">#{ticket.id}</span>
                            <Show when={ticket.comment_count}><span title="Comments">{ticket.comment_count} {ticket.comment_count === 1 ? "comment" : "comments"}</span></Show>
                            <Show when={!fixed()}><select aria-label={`Move ${ticket.title} to a column`} onChange={(e) => {
                              const to = columns().find((c) => String(c.id) === e.currentTarget.value)!;
                              void move(ticket, to, Infinity);
                            }}>
                              <For each={columns()}>{(c) => <option value={c.id} selected={c.id === column.id}>{c.id === column.id ? "Move" : c.name}</option>}</For>
                            </select></Show>
                            <Show when={ticket.assignee}>{(name) => <span class="holder" title={`Assigned to ${name()}`}><Avatar name={name()} /></span>}</Show>
                          </footer>
                        </article>
                      </li>
                    )}
                  </For>
                  <Show when={marker(cards().length)}><li><div class="slot" /></li></Show>
                  <Show when={tickets.value() && !cards().length && !marker(0)}><li class="column-empty">{inColumn().get(column.id)?.length ? "None with these tags" : "No tickets"}</li></Show>
                </ul>
              </section>
            );
          }}
        </For>
        <Show when={mayManage() && board.value()}><button class="add-column" onClick={() => setAsking({ to: "add" })}>Add column</button></Show>
      </div>
      <p class="keys" id="move-help" hidden={fixed()}>Drag a card to move it, or focus one and press Shift with an arrow key.<Show when={mayManage()}> Columns move the same way, by their heading or its menu.</Show></p>
      <Show when={asking()?.to === "add"}><ColumnForm archived={note()} board={board.value()!} onClose={() => setAsking(undefined)} onAdded={async (id) => {
        await board.refresh();
        document.getElementById(`c${id}`)?.scrollIntoView({ inline: "nearest", block: "nearest" });
      }} /></Show>
      <Show when={asked("edit")}>{(column) => <ColumnForm archived={note()} board={board.value()!} column={column()} onClose={() => setAsking(undefined)} />}</Show>
      <Show when={asked("delete")}>{(column) => <DeleteColumn note={note()} column={column()} columns={columns()} count={inColumn().get(column().id)?.length ?? 0} archived={column().archived_count} onRefused={() => Promise.all([board.refresh(), tickets.refresh()])} onClose={() => setAsking(undefined)} />}</Show>
      <Show when={creating()}><NewTicket archived={note()} board={board.value()} onClose={() => setCreating(false)} onCreated={() => {}} /></Show>
    </Show>
  );
}

/** Add a column, or change `column`. */
function ColumnForm(props: { archived?: Archived; board: Board; column?: Column; onClose: () => void; onAdded?: (id: number) => unknown }) {
  // What it was when the form opened: somebody else's change must not replace what is being typed.
  const before = { name: props.column?.name ?? "", description: props.column?.description ?? "" };
  return (
    <Dialog title={props.column ? "Edit column" : "Add column"} archived={props.archived} onClose={props.onClose}>
      <form class="stack" onSubmit={async (e) => {
        e.preventDefault();
        const form = new FormData(e.currentTarget);
        const now = { name: String(form.get("name")).trim(), description: String(form.get("description")).trim() };
        const changed = Object.fromEntries(Object.entries(now).filter(([key, text]) => text !== before[key as keyof typeof before]));
        const done = !props.column ? await attempt(() => call<Column>("column.create", { board: String(props.board.id), ...changed }))
          : !Object.keys(changed).length || await attempt(() => call<Column>("column.update", { id: props.column!.id, ...changed }));
        if (!done) return;
        if (done !== true && !props.column) void props.onAdded?.(done.id);
        props.onClose();
      }}>
        <label>Name<input name="name" required maxLength={80} value={before.name} ref={(e) => queueMicrotask(() => e.focus())} /></label>
        <label>What belongs here? (optional)<input name="description" maxLength={300} value={before.description} placeholder="Finished, not yet checked" /></label>
        <button class="primary">{props.column ? "Save" : "Add column"}</button>
      </form>
    </Dialog>
  );
}

function DeleteColumn(props: { note?: Archived; column: Column; columns: Column[]; count: number; archived: number; onRefused: () => unknown; onClose: () => void }) {
  const others = () => props.columns.filter((c) => c.id !== props.column.id);
  // The neighbour on the left is the likeliest home, or on the right for the first column.
  const likely = props.columns[props.columns.findIndex((c) => c.id === props.column.id) - 1]?.id ?? others()[0]?.id;
  const [to, setTo] = createSignal(likely);
  const total = () => props.count + props.archived;
  // Undefined once somebody deletes the chosen column: then the user has to choose again.
  const home = () => others().find((c) => c.id === to());
  const stuck = () => !others().length || (total() > 0 && !home());
  const tickets = () => (total() === 1 ? "1 ticket" : `${total()} tickets`);
  return (
    <Dialog title={`Delete ${props.column.name}?`} archived={props.note} onClose={props.onClose}>
      <form class="stack" onSubmit={async (e) => {
        e.preventDefault();
        const [name, moved, target] = [props.column.name, total() && tickets(), home()];
        if (!(await attempt(() => call("column.delete", { id: props.column.id, move_to: moved ? String(target!.id) : null })))) return props.onRefused();
        say(moved ? `Deleted ${name} and moved ${moved} to ${target!.name}.` : `Deleted ${name}.`);
        props.onClose();
      }}>
        <Show when={total()} fallback={<p>It has no tickets.</p>}>
          <p>Its {tickets()}{props.archived ? `, ${props.archived === total() ? (total() === 1 ? "which is" : "all") : `${props.archived} of them`} archived,` : ""} will move to the bottom of another column, in the same order.</p>
          <label>Move {tickets()} to<select onChange={(e) => setTo(Number(e.currentTarget.value))}>
            <Show when={!home()}><option value="" selected disabled>Choose a column</option></Show>
            <For each={others()}>{(c) => <option value={c.id} selected={c.id === home()?.id}>{c.name}</option>}</For>
          </select></label>
        </Show>
        <Show when={!others().length}><p class="problem">This is now the only column. A board needs at least one.</p></Show>
        <Show when={total() && others().length && !home()}><p class="problem">The column you chose was deleted. Choose another.</p></Show>
        <div class="row"><button class="primary" disabled={stuck()}>{total() ? "Move and delete" : "Delete column"}</button><button type="button" onClick={(e) => e.currentTarget.closest("dialog")!.close()}>Cancel</button></div>
      </form>
    </Dialog>
  );
}

/** Used from a board, and from a channel to move a discussion to a ticket. */
export function NewTicket(props: { archived?: Archived; board?: Board; title?: string; description?: string; onClose: () => void; onCreated: (t: Ticket) => unknown }) {
  const { users } = useSession();
  const navigate = useNavigate();
  const boards = live(() => 1, () => all<Board>("board.list"), () => false);
  const [tags, setTags] = createSignal<string[]>([]);
  return (
    <Dialog title="New ticket" archived={props.archived} onClose={props.onClose}>
      <Show when={props.board || boards.value()?.length !== 0} fallback={<p>There is no board yet. <button class="link" onClick={() => navigate("/boards")}>Create one</button></p>}>
        <form class="stack" onSubmit={async (e) => {
          e.preventDefault();
          const form = new FormData(e.currentTarget);
          const text = (name: string) => String(form.get(name) ?? "") || null;
          const made = await attempt(() => call<Ticket & Delivery>("ticket.create", {
            board: String(props.board?.id ?? form.get("board")), title: text("title"), description: text("description"), assign: text("assign"), tags: tags().length ? tags() : null,
          }));
          if (!made) return;
          sayDelivery(made);
          // First, because closing discards what the callback refers to.
          await props.onCreated(made);
          props.onClose();
        }}>
          <label>Title<input name="title" required maxLength={200} value={props.title ?? ""} ref={(e) => queueMicrotask(() => e.focus())} /></label>
          <label>Description<textarea name="description" rows="6" placeholder="Markdown. @name notifies somebody.">{props.description}</textarea></label>
          <div class="field"><span aria-hidden="true">Tags</span><TagField label="Add a tag" create chosen={tags()} onChange={setTags} /></div>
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
