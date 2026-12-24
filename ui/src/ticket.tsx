import { A, useNavigate, useParams } from "@solidjs/router";
import { createEffect, createMemo, createSignal, For, on, Show } from "solid-js";
import { short } from "./address";
import { all, call, type Board, type Comment, type Ticket, type TicketColumnTimes, type TicketEvent } from "./api";
import { People } from "./crew";
import { toComment } from "./links";
import { Files } from "./files";
import { Reactions } from "./reactions";
import { live, type Change } from "./live";
import { span } from "./stats";
import { TextComposer } from "./text-composer";
import { TicketTokens } from "./tokens";
import { Branch, PullRequests } from "./work";
import { Actions, ArchivedNote, attempt, Avatar, CopyLink, Failure, Few, Fyi, Markdown, Menu, PersonName, point, REDACT_WARNING, TicketStatusLabel, Time, useSession } from "./shared";
import { who } from "./who";

export function TicketPage() {
  const params = useParams<{ id: string; comment?: string }>();
  const navigate = useNavigate();
  const { me } = useSession();
  const mayRedact = () => me().kind === "human" && me().admin;
  const id = () => Number(params.id);
  const mine = (c: Change) => (c.type === "ticket" && c.id === id()) || c.type === "redacted";
  const ticketChanged = (c: Change) => mine(c) || c.type === "board";
  const ticket = live(id, (id) => call<Ticket>("ticket.view", { id }), ticketChanged);
  const comments = live(id, (id) => all<Comment>("ticket.comments", { id }), mine);
  const history = live(id, (id) => all<TicketEvent>("ticket.history", { id }), ticketChanged);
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
  const closed = () => t().status === "closed";
  const boardPath = () => `/b/${t().board_id}${closed() ? "?closed=1" : ""}`;
  const tagPath = (tag: string) => {
    const path = t().archived_at || t().board_archived_at
      ? `/tickets?archived=1&board=${t().board_id}&status=${t().status}`
      : boardPath();
    return `${path}${path.includes("?") ? "&" : "?"}tags=${encodeURIComponent(tag)}`;
  };
  const corrections = () => (comments.value() ?? []).filter((c) => c.correction).reverse();
  const others = () => (comments.value() ?? []).filter((c) => !c.correction);
  const Entry = (c: Comment) => (
    <li class="message" id={`comment-${c.id}`} tabIndex={-1}>
      <Avatar name={c.author} />
      <div class="message-body"><p class="byline"><b><PersonName name={c.author} /></b> <Time at={c.created_at} href={toComment(id(), c.id)} /></p><Markdown text={c.body} /><Show when={c.fyi}><Fyi /></Show><Files files={c.files} /><Reactions reactions={c.reactions} /></div>
      <Actions path={toComment(id(), c.id)} kind="comment" id={c.id} redact={mayRedact() && !c.redacted_at} />
    </li>
  );
  /** Put away itself, or along with its board. */
  const fixed = () => !!(t().archived_at || t().board_archived_at);
  const act = (op: string, args: object) => attempt(async () => {
    await call(op, { id: id(), ...args });
    await ticket.refresh();
  });
  const [changingStatus, setChangingStatus] = createSignal(false);
  const changeStatus = async () => {
    setChangingStatus(true);
    await act(closed() ? "ticket.reopen" : "ticket.close", {});
    setChangingStatus(false);
  };

  return (
    <Show when={!ticket.error()} fallback={<Failure error={ticket.error()!} what="ticket" retry={ticket.refresh} />}>
      <Show when={ticket.value()}>
        <header class="bar ticket-bar">
          <A class="back" href={boardPath()}>{t().board}</A>
          <span class="number">#{t().id}</span>
          <span role="status"><TicketStatusLabel status={t().status} /></span>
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
            <Show when={me().kind === "agent" && !fixed()}>
              <div class="ticket-state">
                <button type="button" disabled={changingStatus()} onClick={changeStatus}>{closed() ? "Reopen ticket" : "Close ticket"}</button>
              </div>
            </Show>
            <Show when={t().description} fallback={<p class="gone">No description.</p>}><Markdown text={t().description} /></Show>
            <Files files={t().files} />
            <Reactions reactions={t().reactions} />

            <Show when={corrections().length}>
              <section class="comments" aria-label="Corrections">
                <h2>{corrections().length === 1 ? "Correction" : "Corrections"}</h2>
                <ol class="messages"><For each={corrections()}>{Entry}</For></ol>
              </section>
            </Show>
            <section class="comments" aria-label="Comments">
              <h2>Comments <span>{others().length || ""}</span></h2>
              <ol class="messages"><For each={others()} fallback={<p class="gone">No comments yet.</p>}>{Entry}</For></ol>
              <Show when={me().kind === "human" && !fixed() && comments.value() && id()} keyed>
                {(ticketId) => <TextComposer draftKey={`${me().username}:comment:${ticketId}`} label="Write a comment" action="Post comment"
                  send={(body, idempotency_key) => call<Comment>("ticket.comment", { id: ticketId, body, idempotency_key })}
                  onSent={(sent) => {
                    comments.set((current) => current?.some((c) => c.id === sent.id) ? current : [...current ?? [], sent].toSorted((a, b) => a.id - b.id));
                    navigate(toComment(ticketId, sent.id));
                  }} />}
              </Show>
            </section>
          </div>

          <aside class="facts">
            <dl>
              <dt>Workflow column</dt>
              <dd>{t().column}
                <Show when={board.value()?.columns.find((c) => c.id === t().column_id)?.description}>{(text) => <small class="column-about">{text()}</small>}</Show>
              </dd>
              <Show when={t().closed_at}>
                {(at) => <><dt>Closed</dt><dd><Time at={at()} /></dd></>}
              </Show>
              <Show when={t().tags.length}>
                <dt>Tags</dt>
                <dd class="tags">
                  <For each={t().tags}>{(tag) => <A class="tag" href={tagPath(tag)} title="Show tickets with this tag">{tag}</A>}</For>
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
                <dd class="subscribed"><Few all={t().subscribers!.toSorted((a, b) => a.localeCompare(b, undefined, { numeric: true }))}>{(name) => <PersonName name={name} />}</Few></dd>
              </Show>
              <PullRequests all={t().prs} />
              <Show when={!t().redacted_at}><Branch ticket={t().id} /></Show>
              <Show when={t().tokens}>{(tokens) => <TicketTokens {...tokens()} />}</Show>
              <dt>Created by</dt>
              <dd><PersonName name={t().created_by} avatar /></dd>
            </dl>
            <ColumnTimes id={t().id} affects={ticketChanged} />
            <h2>History</h2>
            <ol class="history">
              <For each={history.value()}>{(e) => (
                <li><b><PersonName name={e.actor} /></b> <For each={describeParts(e)}>{(part) => typeof part === "string" ? part : <PersonName name={part.name} />}</For>, <Time at={e.created_at} /></li>
              )}</For>
            </ol>
          </aside>
        </div>
      </Show>
    </Show>
  );
}

function ColumnTimes(props: { id: number; affects: (change: Change) => boolean }) {
  const timing = live(() => props.id, (id) => call<TicketColumnTimes>("ticket.column-times", { id }), props.affects);
  const columns = () => timing.value()?.columns ?? [];
  const longest = createMemo(() => columns().reduce((most, column) => Math.max(most, column.seconds), 1));
  return (
    <section class="column-times" aria-labelledby="column-times-heading">
      <h2 id="column-times-heading">Time in each column</h2>
      <Show when={timing.error()}>
        <p class="notice" role="status">Column times could not load.{" "}
          <Show when={timing.value()}>Showing the last loaded times.{" "}</Show>
          <button type="button" class="link" onClick={timing.refresh}>Try again</button>
        </p>
      </Show>
      <Show when={timing.value()} fallback={<Show when={!timing.error()}><p class="fine" role="status">Loading column times…</p></Show>}>
        <Show when={columns().length} fallback={<p class="fine">No time recorded yet.</p>}>
          <ol class="column-time-list" role="list">
            <For each={columns()}>{(column) => (
              <li>
                <span class="column-time-name">{column.name}</span>
                <span class="column-time-duration">{span(column.seconds)}<Show when={column.active}> · Current</Show></span>
                <span class="column-time-track" aria-hidden="true">
                  <span style={{ width: `${column.seconds / longest() * 100}%` }} />
                </span>
              </li>
            )}</For>
          </ol>
        </Show>
      </Show>
    </section>
  );
}

type HistoryPart = string | { name: string };
type HistoryEvent = Pick<TicketEvent, "type" | "data" | "actor">;

const named = (names: string[]): HistoryPart[] => names.flatMap((name, i) =>
  i === 0 ? [{ name }] : [i === names.length - 1 ? " and " : ", ", { name }]);

/** Who came and who went. One that changes only itself needs no name. */
const changed = (d: Record<string, string[]>, actor: string, add: string, remove: string, added = "", removed = "") => {
  const [came, went] = [d.added ?? [], d.removed ?? []];
  const itself = (list: string[]) => list.length === 1 && list[0] === actor;
  const parts: HistoryPart[] = [];
  if (came.length) parts.push(...(itself(came) ? [added ? "will review it" : "took it"] : [`${add} `, ...named(came), added]));
  if (came.length && went.length) parts.push(" and ");
  if (went.length) parts.push(...(itself(went) ? [removed ? "no longer reviews it" : "released it"] : [`${remove} `, ...named(went), removed]));
  return parts.length ? parts : ["changed nothing"];
};

export function describe(e: HistoryEvent): string {
  return describeParts(e).map((part) => typeof part === "string" ? part : part.name).join("");
}

/** Keep names separate from the surrounding text so history can link each one. */
function describeParts(e: HistoryEvent): HistoryPart[] {
  const d = e.data as Record<string, string & string[]>;
  switch (e.type) {
    case "created": {
      const assignees = d.assignees ?? (d.assignee ? [d.assignee] : []);
      const parts: HistoryPart[] = ["created it"];
      if (assignees.length) parts.push(" for ", ...named(assignees));
      if (d.reviewers?.length) parts.push(" and asked ", ...named(d.reviewers), " to review it");
      return parts;
    }
    case "updated": return [`edited the ${d.fields!.join(" and ")}`];
    case "moved": return [d.from === d.to ? `reordered it in ${d.to}` : `moved it from ${d.from} to ${d.to}`];
    case "closed": return ["closed it"];
    case "reopened": return ["reopened it"];
    case "claimed": return ["claimed it"];
    case "released": return [d.automatic ? "is no longer the assignee, since people cannot have tickets" : "released it"];
    case "assigned": return ["assigned it to ", { name: d.to }];
    case "force_released": return ["took it from ", { name: d.from }, d.reason ? `: ${d.reason}` : ""];
    case "tagged": {
      const said = [d.added?.length && `added ${d.added.join(", ")}`, d.removed?.length && `removed ${d.removed.join(", ")}`].filter(Boolean);
      return [said.join(" and ") || "changed the tags"];
    }
    case "work_set": return [`linked ${[d.branch && `branch ${d.branch}`, d.pr && "a PR"].filter(Boolean).join(" and ")}`];
    case "work_cleared": return ["removed the branch"];
    case "prs_changed": return [[d.added?.length && `added ${who(d.added.map(short))}`, d.removed?.length && `removed ${who(d.removed.map(short))}`].filter(Boolean).join(" and ") || "changed the pull requests"];
    case "assignees_changed":
      // Its actor is the one who was removed.
      if (d.automatic) return ["is no longer an assignee, since people cannot have tickets"];
      return [...changed(d, e.actor, "assigned", "took it from"), d.reason ? `: ${d.reason}` : ""];
    case "reviewers_changed": return changed(d, e.actor, "asked", "removed", " to review it", " as a reviewer");
    case "archived": return ["archived it"];
    case "restored": return ["restored it"];
    case "commented": return ["commented"];
    case "redacted": return [`redacted the ${d.kind}`];
    default: return [e.type];
  }
}
