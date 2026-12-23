import { A, useParams } from "@solidjs/router";
import { createEffect, createSignal, For, on, Show } from "solid-js";
import { all, call, type Board, type Comment, type Delivery, type Ticket, type TicketEvent } from "./api";
import { live } from "./live";
import { TagField } from "./tags";
import { WorkFacts } from "./work";
import { ArchivedNote, attempt, Avatar, Composer, Failure, Markdown, Menu, REDACT_WARNING, sayDelivery, Time, useSession } from "./shared";

export function TicketPage() {
  const params = useParams<{ id: string }>();
  const { me, users } = useSession();
  const id = () => Number(params.id);
  const mine = (c: { type: string; id?: number }) => (c.type === "ticket" && c.id === id()) || c.type === "redacted";
  const ticket = live(id, (id) => call<Ticket>("ticket.view", { id }), (c) => mine(c) || c.type === "board");
  const comments = live(id, (id) => all<Comment>("ticket.comments", { id }), mine);
  const history = live(id, (id) => all<TicketEvent>("ticket.history", { id }), mine);
  const board = live(() => ticket.value()?.board_id, (id) => call<Board>("board.view", { board: String(id) }), (c) => c.type === "board");
  const [editing, setEditing] = createSignal(false);
  createEffect(on([id, () => ticket.value()?.redacted_at], () => setEditing(false)));

  const t = () => ticket.value()!;
  /** Put away itself, or along with its board. */
  const fixed = () => !!(t().archived_at || t().board_archived_at);
  /** Whom a comment reaches without a mention. */
  const reached = () => (t().assignee ? [t().assignee!] : []);
  const act = (op: string, args: object = {}) => attempt(async () => {
    const done = await call<Ticket & Partial<Delivery>>(op, { id: id(), ...args });
    await ticket.refresh();
    return done;
  });

  return (
    <Show when={!ticket.error()} fallback={<Failure error={ticket.error()!} what="ticket" retry={ticket.refresh} />}>
      <Show when={ticket.value()}>
        <header class="bar">
          <A class="back" href={`/b/${t().board_id}`}>{t().board}</A>
          <span class="number">#{t().id}</span>
          <span class="spacer" />
          <Menu label="More actions">
            <Show when={!fixed()}>
              <button onClick={() => setEditing(true)}>Edit</button>
              <button onClick={() => act("ticket.archive")}>Archive</button>
            </Show>
            <Show when={!fixed() && me().admin && t().assignee && t().assignee !== me().username}>
              <button onClick={() => { const reason = prompt(`Take this ticket away from ${t().assignee}? You can give a reason.`); if (reason !== null) void act("admin.release", { reason: reason.trim() || null }); }}>Force release</button>
            </Show>
            <Show when={me().admin}><button class="danger" onClick={() => confirm(REDACT_WARNING) && act("admin.redact", { kind: "ticket" })}>Redact</button></Show>
          </Menu>
        </header>
        <Show when={t().board_archived_at} fallback={<Show when={t().archived_at}>{(at) => <ArchivedNote what="ticket" at={at()} restore={() => act("ticket.restore")} />}</Show>}>
          {(at) => <ArchivedNote what="ticket's board" at={at()}><A href={`/b/${t().board_id}`}>Open the board</A></ArchivedNote>}
        </Show>
        <div class="scroll ticket">
          <div class="ticket-main">
            <Show when={!editing()} fallback={
              <form class="stack" onSubmit={async (e) => {
                e.preventDefault();
                const form = new FormData(e.currentTarget);
                const done = await act("ticket.update", { title: form.get("title"), description: form.get("description") });
                if (done) { sayDelivery(done as Delivery); setEditing(false); }
              }}>
                {/* Read-only while archived, but the draft stays. The title is a default, so that
                    somebody else's change becomes the starting value and never replaces what was typed. */}
                <fieldset class="stack" disabled={fixed()}>
                  <label>Title<input name="title" required maxLength={200} ref={(e) => createEffect(() => (e.defaultValue = t().title))} /></label>
                  <label>Description<textarea name="description" rows="10">{t().description}</textarea></label>
                </fieldset>
                <div class="row"><button class="primary" disabled={fixed()}>Save</button><button type="button" onClick={() => setEditing(false)}>Cancel</button></div>
              </form>
            }>
              <h1>{t().title}</h1>
              <Show when={t().description} fallback={<p class="gone">No description. <Show when={!fixed()}><button class="link" onClick={() => setEditing(true)}>Add one</button></Show></p>}><Markdown text={t().description} /></Show>
            </Show>

            <section class="comments" aria-label="Comments">
              <h2>Comments <span>{comments.value()?.length || ""}</span></h2>
              <ol class="messages">
                <For each={comments.value()} fallback={<p class="gone">No comments yet.</p>}>
                  {(c) => (
                    <li class="message">
                      <Avatar name={c.author} />
                      <div class="message-body"><p class="byline"><b>{c.author}</b> <Time at={c.created_at} /></p><Markdown text={c.body} /></div>
                      <Show when={me().admin && !c.redacted_at}>
                        <div class="actions"><Menu label="More actions"><button class="danger" onClick={() => confirm(REDACT_WARNING) && attempt(() => call("admin.redact", { kind: "comment", id: c.id }))}>Redact</button></Menu></div>
                      </Show>
                    </li>
                  )}
                </For>
              </ol>
              {/* Hidden, not removed: a draft survives until the ticket is restored. */}
              <div hidden={fixed()}><Composer label="Write a comment" button="Comment" also={reached()} onSend={async (body) => sayDelivery(await call<Comment & Delivery>("ticket.comment", { id: id(), body }))} /></div>
            </section>
          </div>

          <aside class="facts">
            <dl>
              <dt>Column</dt>
              <dd><select aria-label="Column" disabled={fixed()} onChange={(e) => act("ticket.move", { column: e.currentTarget.value })}>
                <For each={board.value()?.columns}>{(c) => <option value={c.id} selected={c.id === t().column_id}>{c.name}</option>}</For>
              </select>
                <Show when={board.value()?.columns.find((c) => c.id === t().column_id)?.description}>{(text) => <small class="column-about">{text()}</small>}</Show>
              </dd>
              <dt>Held by</dt>
              <dd>
                <Show when={t().assignee} fallback={fixed() ? "Nobody" :
                  <>
                    <button class="primary" onClick={() => act("ticket.claim")}>Claim it</button>
                    <select aria-label="Assign to" onChange={(e) => { void act("ticket.assign", { username: e.currentTarget.value }); }}>
                      <option value="">or assign</option><For each={users().filter((u) => !u.suspended)}>{(u) => <option>{u.username}</option>}</For>
                    </select>
                  </>
                }>
                  {(name) => (
                    <>
                      <span class="person"><Avatar name={name()} />{name()}</span>
                      <Show when={name() === me().username && !fixed()}><button onClick={() => act("ticket.release")}>Release</button></Show>
                    </>
                  )}
                </Show>
              </dd>
              <Show when={!t().redacted_at && (t().tags.length || !fixed())}>
              <dt>Tags</dt>
              <dd class="ticket-tags">
                <TagField label="Add a tag" create fixed={fixed()} chosen={t().tags} href={(tag) => `${t().archived_at ? `/tickets?archived=1&board=${t().board_id}&` : `/b/${t().board_id}?`}tags=${encodeURIComponent(tag)}`}
                  onChange={(_, { add, remove }) => act("ticket.tag", { add: add ? [add] : null, remove: remove ? [remove] : null })} />
              </dd>
              </Show>
              <Show when={!t().redacted_at}>
                <WorkFacts ticket={t().id} />
              </Show>
              <dt>Created by</dt>
              <dd><span class="person"><Avatar name={t().created_by} />{t().created_by}</span></dd>
            </dl>
            <h2>History</h2>
            <ol class="history">
              <For each={history.value()}>{(e) => <li><b>{e.actor}</b> {describe(e)} <Time at={e.created_at} /></li>}</For>
            </ol>
          </aside>
        </div>
      </Show>
    </Show>
  );
}

export function describe(e: Pick<TicketEvent, "type" | "data">): string {
  const d = e.data as Record<string, string & string[]>;
  switch (e.type) {
    case "created": return d.assignee ? `created it for ${d.assignee}` : "created it";
    case "updated": return `edited the ${d.fields!.join(" and ")}`;
    case "moved": return `moved it from ${d.from} to ${d.to}`;
    case "claimed": return "claimed it";
    case "released": return "released it";
    case "assigned": return `assigned it to ${d.to}`;
    case "force_released": return `took it from ${d.from}${d.reason ? `: ${d.reason}` : ""}`;
    case "tagged": {
      const said = [d.added?.length && `added ${d.added.join(", ")}`, d.removed?.length && `removed ${d.removed.join(", ")}`].filter(Boolean);
      return said.join(" and ") || "changed the tags";
    }
    case "work_set": return `linked ${[d.branch && `branch ${d.branch}`, d.pr && "a PR"].filter(Boolean).join(" and ")}`;
    case "work_cleared": return "removed the branch and PR";
    case "archived": return "archived it";
    case "restored": return "restored it";
    case "commented": return "commented";
    case "redacted": return `redacted the ${d.kind}`;
    default: return e.type;
  }
}
