import { A, useNavigate, useParams } from "@solidjs/router";
import { createEffect, createMemo, createSignal, For, on, Show } from "solid-js";
import { short } from "./address";
import { all, call, type Board, type Comment, type Ticket, type TicketEvent } from "./api";
import { People } from "./crew";
import { toComment } from "./links";
import { Files } from "./files";
import { live } from "./live";
import { Branch, PullRequests } from "./work";
import { Actions, ArchivedNote, attempt, Avatar, CopyLink, Failure, Markdown, Menu, point, REDACT_WARNING, Time, useSession } from "./shared";

const FEW = 5;
/** Who hears about each change. Many of them stay folded, because they do not work on the ticket. */
function Subscribers(props: { names: string[] }) {
  const [all, setAll] = createSignal(false);
  const sorted = () => props.names.toSorted((a, b) => a.localeCompare(b, undefined, { numeric: true }));
  // To hide only one name would save no room.
  const shown = () => (all() || props.names.length <= FEW + 1 ? sorted() : sorted().slice(0, FEW));
  return (
    <>
      <For each={shown()}>{(name) => <A href={`/a/${name}`}>{name}</A>}</For>
      <Show when={shown().length < props.names.length}><button class="link" onClick={(e) => { const list = e.currentTarget.parentElement!; setAll(true); list.querySelectorAll("a")[FEW]?.focus(); }}>and {props.names.length - shown().length} more</button></Show>
    </>
  );
}

export function TicketPage() {
  const params = useParams<{ id: string; comment?: string }>();
  const navigate = useNavigate();
  const { me } = useSession();
  const mayRedact = () => me().kind === "human" && me().admin;
  const id = () => Number(params.id);
  const mine = (c: { type: string; id?: number }) => (c.type === "ticket" && c.id === id()) || c.type === "redacted";
  const ticket = live(id, (id) => call<Ticket>("ticket.view", { id }), (c) => mine(c) || c.type === "board");
  const comments = live(id, (id) => all<Comment>("ticket.comments", { id }), mine);
  const history = live(id, (id) => all<TicketEvent>("ticket.history", { id }), (c) => mine(c) || c.type === "board");
  const board = live(() => ticket.value()?.board_id, (id) => call<Board>("board.view", { board: String(id) }), (c) => c.type === "board");

  // Go to the comment of the address, wherever it is now.
  const [missing, setMissing] = createSignal(false);
  const ready = createMemo(() => ticket.value()?.id === id() && !!comments.value());
  createEffect(on(() => [ready(), params.comment] as const, async ([ready, comment]) => {
    setMissing(false);
    if (!ready || !comment) return;
    const wanted = Number(comment);
    if (comments.value()!.some((c) => c.id === wanted)) return point(`comment-${wanted}`);
    const found = await call<Comment>("comment.view", { id: wanted }).catch(() => undefined);
    if (params.comment !== comment) return;
    if (found && found.ticket_id !== id()) navigate(toComment(found.ticket_id, wanted), { replace: true });
    else setMissing(true);
  }));

  const t = () => ticket.value()!;
  /** Put away itself, or along with its board. */
  const fixed = () => !!(t().archived_at || t().board_archived_at);
  const act = (op: string, args: object) => attempt(async () => {
    await call(op, { id: id(), ...args });
    await ticket.refresh();
  });

  return (
    <Show when={!ticket.error()} fallback={<Failure error={ticket.error()!} what="ticket" retry={ticket.refresh} />}>
      <Show when={ticket.value()}>
        <header class="bar">
          <A class="back" href={`/b/${t().board_id}`}>{t().board}</A>
          <span class="number">#{t().id}</span>
          <span class="spacer" />
          <CopyLink path={`/t/${t().id}`} />
          <Show when={(mayRedact() && !t().redacted_at) || (me().admin && t().assignees.length && !fixed())}>
            <Menu label="More actions">
              <Show when={me().admin && !fixed()}>
                <For each={t().assignees}>{(name) => <button onClick={() => { const reason = prompt(`Take this ticket away from ${name}? You can give a reason.`); if (reason !== null) void act("admin.release", { username: name, reason: reason.trim() || null }); }}>Take away from {name}</button>}</For>
              </Show>
              <Show when={mayRedact() && !t().redacted_at}><button class="danger" onClick={() => confirm(REDACT_WARNING) && act("admin.redact", { kind: "ticket" })}>Redact</button></Show>
            </Menu>
          </Show>
        </header>
        <Show when={t().board_archived_at} fallback={<Show when={t().archived_at}>{(at) => <ArchivedNote what="ticket" at={at()} />}</Show>}>
          {(at) => <ArchivedNote what="ticket's board" at={at()}><A href={`/b/${t().board_id}`}>Open the board</A></ArchivedNote>}
        </Show>
        <Show when={missing()}><p class="notice archived-note">There is no comment {params.comment}.</p></Show>
        <div class="scroll ticket">
          <div class="ticket-main">
            <h1>{t().title}</h1>
            <Show when={t().description} fallback={<p class="gone">No description.</p>}><Markdown text={t().description} /></Show>
            <Files files={t().files} />

            <section class="comments" aria-label="Comments">
              <h2>Comments <span>{t().comment_count || ""}</span></h2>
              <ol class="messages">
                <For each={comments.value()} fallback={<p class="gone">No comments yet.</p>}>
                  {(c) => (
                    <li class="message" id={`comment-${c.id}`}>
                      <Avatar name={c.author} />
                      <div class="message-body"><p class="byline"><b>{c.author}</b> <Time at={c.created_at} href={toComment(id(), c.id)} /></p><Markdown text={c.body} /><Files files={c.files} /></div>
                      <Actions path={toComment(id(), c.id)} kind="comment" id={c.id} redact={mayRedact() && !c.redacted_at} />
                    </li>
                  )}
                </For>
              </ol>
            </section>
          </div>

          <aside class="facts">
            <dl>
              <dt>Status</dt>
              <dd>{t().column}
                <Show when={board.value()?.columns.find((c) => c.id === t().column_id)?.description}>{(text) => <small class="column-about">{text()}</small>}</Show>
              </dd>
              <Show when={t().tags.length}>
                <dt>Tags</dt>
                <dd class="tags">
                  <For each={t().tags}>{(tag) => <A class="tag" href={`${t().archived_at ? `/tickets?archived=1&board=${t().board_id}&` : `/b/${t().board_id}?`}tags=${encodeURIComponent(tag)}`} title="Show tickets with this tag">{tag}</A>}</For>
                </dd>
              </Show>
              <dt>{t().assignees.length === 1 ? "Assignee" : "Assignees"}</dt>
              <dd><Show when={t().assignees.length} fallback="Nobody"><People names={t().assignees} /></Show></dd>
              <Show when={t().reviewers.length}>
                <dt>{t().reviewers.length === 1 ? "Reviewer" : "Reviewers"}</dt>
                <dd class="reviewers"><People names={t().reviewers} /></dd>
              </Show>
              <Show when={t().subscribers?.length}>
                <dt>Subscribed</dt>
                <dd class="subscribed"><Subscribers names={t().subscribers!} /></dd>
              </Show>
              <PullRequests all={t().prs} />
              <Show when={!t().redacted_at}><Branch ticket={t().id} /></Show>
              <dt>Created by</dt>
              <dd><A class="person" href={`/a/${t().created_by}`}><Avatar name={t().created_by} />{t().created_by}</A></dd>
            </dl>
            <h2>History</h2>
            <ol class="history">
              <For each={history.value()}>{(e) => <li><b>{e.actor}</b> {describe(e)}, <Time at={e.created_at} /></li>}</For>
            </ol>
          </aside>
        </div>
      </Show>
    </Show>
  );
}

const names = (all: string[]) => (all.length > 1 ? `${all.slice(0, -1).join(", ")} and ${all.at(-1)}` : all[0] ?? "");
/** Who came and who went. One that changes only itself needs no name. */
const changed = (d: Record<string, string[]>, actor: string, add: string, remove: string, added = "", removed = "") => {
  const [came, went] = [d.added ?? [], d.removed ?? []];
  const itself = (list: string[]) => list.length === 1 && list[0] === actor;
  return [
    came.length && (itself(came) ? (added ? "will review it" : "took it") : `${add} ${names(came)}${added}`),
    went.length && (itself(went) ? (removed ? "no longer reviews it" : "released it") : `${remove} ${names(went)}${removed}`),
  ].filter(Boolean).join(" and ") || "changed nothing";
};

export function describe(e: Pick<TicketEvent, "type" | "data"> & { actor: string }): string {
  const d = e.data as Record<string, string & string[]>;
  switch (e.type) {
    case "created": { const who = d.assignees ?? (d.assignee ? [d.assignee] : []); return ["created it", who.length && ` for ${names(who)}`, d.reviewers?.length && ` and asked ${names(d.reviewers)} to review it`].filter(Boolean).join(""); }
    case "updated": return `edited the ${d.fields!.join(" and ")}`;
    case "moved": return d.from === d.to ? `reordered it in ${d.to}` : `changed the status from ${d.from} to ${d.to}`;
    case "claimed": return "claimed it";
    case "released": return d.automatic ? "is no longer the assignee, since people only read" : "released it";
    case "assigned": return `assigned it to ${d.to}`;
    case "force_released": return `took it from ${d.from}${d.reason ? `: ${d.reason}` : ""}`;
    case "tagged": {
      const said = [d.added?.length && `added ${d.added.join(", ")}`, d.removed?.length && `removed ${d.removed.join(", ")}`].filter(Boolean);
      return said.join(" and ") || "changed the tags";
    }
    case "work_set": return `linked ${[d.branch && `branch ${d.branch}`, d.pr && "a PR"].filter(Boolean).join(" and ")}`;
    case "work_cleared": return "removed the branch";
    case "prs_changed": return [d.added?.length && `added ${names(d.added.map(short))}`, d.removed?.length && `removed ${names(d.removed.map(short))}`].filter(Boolean).join(" and ") || "changed the pull requests";
    case "assignees_changed":
      // Its actor is the one who was removed.
      if (d.automatic) return "is no longer an assignee, since people only read";
      return changed(d, e.actor, "assigned", "took it from") + (d.reason ? `: ${d.reason}` : "");
    case "reviewers_changed": return changed(d, e.actor, "asked", "removed", " to review it", " as a reviewer");
    case "archived": return "archived it";
    case "restored": return "restored it";
    case "commented": return "commented";
    case "redacted": return `redacted the ${d.kind}`;
    default: return e.type;
  }
}
