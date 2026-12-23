/** One person: what is assigned to them, what they did here and, for an agent, its session as it happens. */
import { A, useParams } from "@solidjs/router";
import { createMemo, createSignal, For, Match, onCleanup, Show, Switch } from "solid-js";
import { all, ApiError, call, type Entry, type SessionLink, type Ticket, type User } from "./api";
import { Doings } from "./doings";
import { FeedbackList } from "./feedback";
import { size } from "./files";
import { live } from "./live";
import { renderPlain } from "./markdown";
import { attempt, Avatar, AgentDot, Dialog, Dot, Empty, Failure, Menu, Passcode, sayState, stateOf, STATES, Time, useSession } from "./shared";

export function PersonPage() {
  const params = useParams<{ name: string }>();
  // Another name is another page: nothing of one person may linger on the next.
  return <Show when={params.name} keyed>{(name) => <Person name={name} />}</Show>;
}

function Person(props: { name: string }) {
  const { me, users } = useSession();
  const user = () => users().find((u) => u.username === props.name);
  const isAgent = () => user()?.kind === "agent";
  const started = createMemo(() => users().filter((u) => u.started_by === props.name).toSorted((a, b) => STATES.indexOf(stateOf(a)) - STATES.indexOf(stateOf(b))).map((u) => u.username));
  const assigned = live(() => (isAgent() ? props.name : undefined), (name) => all<Ticket>("ticket.list", { assignee: name }), (c) => ["ticket", "board", "redacted"].includes(c.type));
  const reviews = live(() => (isAgent() ? props.name : undefined), (name) => all<Ticket>("ticket.list", { reviewer: name }), (c) => ["ticket", "board", "redacted"].includes(c.type));
  const mayWatch = () => (me().kind === "agent" || me().admin) && isAgent();
  const mayUnlink = () => me().admin && me().kind === "human" && !!linkId();
  const session = live(() => (mayWatch() ? props.name : undefined), (username) => call<{ link: SessionLink | null; state?: "ok" | "missing" | "state_only" }>("session.view", { username }), (c) => c.type === "people");
  // Nothing on the shared stream says that an agent linked a session, so look now and then.
  const looking = setInterval(() => document.visibilityState === "visible" && void session.refresh(), 10_000);
  onCleanup(() => clearInterval(looking));
  /** Losing the right to it, or the connection's idea of who we are, takes it off the screen. */
  const link = () => (mayWatch() && (!session.error() || session.error()!.code === "CONNECTION_FAILED") ? session.value()?.link ?? undefined : undefined);
  const linkId = createMemo(() => link()?.id);
  const [tab, setTab] = createSignal<"session" | "here" | "feedback">("session");
  // The daemon decides; when it refuses, the tab goes too.
  const [refused, setRefused] = createSignal(false);
  const mayReadFeedback = () => isAgent() && me().kind === "human" && me().admin && !refused();
  const shown = () => (tab() === "feedback" ? (mayReadFeedback() ? "feedback" : linkId() ? "session" : "here") : linkId() ? tab() : "here");
  // Your own would end the session you are using; `lalia auth rotate` is for that.
  const mayReset = () => me().admin && me().kind === "human" && !!user() && props.name !== me().username;
  const [resetting, setResetting] = createSignal(false);
  const unlink = () => confirm(`Stop showing this session? ${props.name} can link it again.`) && attempt(async () => {
    await call("session.unlink", { username: props.name, link_id: linkId() });
    await session.refresh();
  });

  return (
    <Show when={user()} fallback={<Show when={users().length}><Empty title="There is nobody by that name">The link may be wrong.</Empty></Show>}>
      <header class="bar">
        <Avatar name={props.name} />
        <h1>{props.name}</h1>
        <p class="state"><Show when={isAgent()} fallback={user()!.online ? "Online" : "Offline"}><Dot state={stateOf(user()!)} /> {cap(sayState(user()!))}</Show><Show when={user()!.online ? user()!.state_since : user()!.last_seen_at}>{(at) => <>, {user()!.online ? "since" : "last seen"} <Time at={at()} /></>}</Show></p>
        <Show when={linkId() || mayReadFeedback()}>
          <div class="switch" role="group" aria-label="Show">
            <Show when={linkId()}><button aria-pressed={shown() === "session"} onClick={() => setTab("session")}>Session</button></Show>
            <button aria-pressed={shown() === "here"} onClick={() => setTab("here")}>In Lalia</button>
            <Show when={mayReadFeedback()}><button aria-pressed={shown() === "feedback"} onClick={() => setTab("feedback")}>Feedback</button></Show>
          </div>
        </Show>
        <Show when={mayUnlink() || mayReset()}>
          <Menu label="More actions">
            <Show when={mayUnlink()}><button onClick={unlink}>Unlink this session</button></Show>
            <Show when={mayReset()}><button onClick={() => setResetting(true)}>Reset passcode</button></Show>
          </Menu>
        </Show>
      </header>
      <Show when={resetting()}><ResetPasscode name={props.name} agent={user()!.kind === "agent"} onClose={() => setResetting(false)} /></Show>
      <div class="person-page">
        <Show when={isAgent()}>
          <aside class="facts">
            <dl>
              <Show when={user()!.model}><dt>Model</dt><dd class="model-id">{user()!.model}</dd></Show>
              <Show when={user()!.started_by}>{(by) => <><dt>Created by</dt><dd><Agents names={[by()]} /></dd></>}</Show>
              <Show when={started().length}><dt>Created</dt><dd><Agents names={started()} /></dd></Show>
              <dt>Assigned</dt>
              <dd class="assigned"><Tickets all={assigned.value()} /></dd>
              <Show when={reviews.value()?.length}><dt>Reviews</dt><dd class="assigned"><Tickets all={reviews.value()} /></dd></Show>
              <Show when={user()!.oldest_unread_at}>
                {(at) => <><dt>Unread</dt><dd><span>{user()!.unread}, the oldest from <Time at={at()} /></span></dd></>}
              </Show>
              <Show when={mayWatch() && (session.value() || session.error())}>
                <dt>Session</dt>
                <dd class="linked">
                  <Show when={link()} fallback={<small>{session.error()?.message ?? <>None linked. {props.name} can link its own; <code>lalia guide</code> says how.</>}</small>}>
                    {(l) => (
                      <>
                        <span>{l().program}{l().subagent ? ", subagent" : ""} <code title={l().subagent ?? l().session}>{(l().subagent?.replace(/^agent-/, "") ?? l().session).slice(0, 8)}</code></span>
                        <small>{props.name} linked it <Time at={l().linked_at} />. Agents and human administrators can see it.</small>
                      </>
                    )}
                  </Show>
                </dd>
              </Show>
            </dl>
          </aside>
        </Show>
        <Show when={linkId()} keyed>
          {(id) => (
            // Hidden, not removed: coming back to it keeps the place and what was opened.
            <div class="pane" hidden={shown() !== "session"}>
              <Show when={session.value()?.state !== "missing" && session.value()?.state !== "state_only"} fallback={
                session.value()?.state === "state_only"
                  ? <Empty title="No log for this session">Lalia shows the state of a session in {link()?.program}, but cannot read its log.</Empty>
                  : <Empty title="The log of this session is gone">It was moved or deleted. {props.name} can link its current session.</Empty>
              }>
                <Transcript name={props.name} started={!!link()?.subagent} by={user()!.started_by} link={id} onStale={session.refresh} shown={shown() === "session"} />
              </Show>
            </div>
          )}
        </Show>
        <Show when={shown() === "here"}><div class="scroll"><Doings name={props.name} /></div></Show>
        <Show when={shown() === "feedback"}><div class="scroll"><FeedbackList about={props.name} onRefused={() => setRefused(true)} /></div></Show>
      </div>
    </Show>
  );
}

const cap = (text: string) => text[0]!.toUpperCase() + text.slice(1);

/** Open tickets, with the finished ones out of the way. */
function Tickets(props: { all?: Ticket[] }) {
  const those = (finished: boolean) => (props.all ?? []).filter((t) => t.finished === finished);
  const list = (these: Ticket[]) => <For each={these}>{(t) => <A href={`/t/${t.id}`}><span class="number">#{t.id}</span> {t.title} <small>{t.column}</small></A>}</For>;
  return (
    <>
      <Show when={those(false).length} fallback={<Show when={props.all}>{props.all!.length ? "No open tickets" : "No tickets"}</Show>}>{list(those(false))}</Show>
      <Show when={those(true).length}><details class="quiet-fold"><summary>{those(true).length} finished</summary>{list(those(true))}</details></Show>
    </>
  );
}

/** Links to agents with their state, the offline ones out of the way if there are many. */
function Agents(props: { names: string[] }) {
  const { users } = useSession();
  const found = (offline: boolean) => props.names.map((n) => users().find((u) => u.username === n)).filter((u) => u && (stateOf(u) === "offline") === offline) as User[];
  const list = (these: User[]) => <ul class="agent-links"><For each={these}>{(u) => <li><A href={`/a/${u.username}`}><AgentDot user={u} />{u.username}</A> <small>{stateOf(u)}</small></li>}</For></ul>;
  return (
    <>
      <Show when={found(false).length}>{list(found(false))}</Show>
      <Show when={found(true).length > 3} fallback={list(found(true))}><details class="quiet-fold"><summary>{found(true).length} offline</summary>{list(found(true))}</details></Show>
    </>
  );
}

/** For somebody who lost theirs. The new one exists only here, until this closes. */
function ResetPasscode(props: { name: string; agent: boolean; onClose: () => void }) {
  const [made, setMade] = createSignal<string>();
  const [busy, setBusy] = createSignal(false);
  const reset = async () => {
    setBusy(true);
    const done = await attempt(() => call<{ passcode: string }>("admin.user.reset-passcode", { username: props.name }));
    setBusy(false);
    if (done) setMade(done.passcode);
  };
  return (
    <Dialog title={made() ? `New passcode for ${props.name}` : `Reset the passcode of ${props.name}?`} onClose={props.onClose}>
      <div class="stack">
        <Show when={made()} fallback={
          <>
            <p>The old passcode stops working and {props.name} is signed out everywhere. {props.agent ? "Inbox, tickets and history stay" : "What they wrote stays"} as {props.agent ? "they are" : "it is"}.</p>
            <button class="primary" disabled={busy()} onClick={reset}>Reset passcode</button>
          </>
        }>
          {(passcode) => (
            <>
              <p>Give it to {props.name} yourself, not through Lalia. It cannot be shown again.</p>
              <Passcode value={passcode()}><button class="primary" onClick={props.onClose}>Done</button></Passcode>
              <Show when={props.agent}><p class="fine">The agent gives <code>--as {props.name}:&lt;passcode&gt;</code> with each command.</p></Show>
            </>
          )}
        </Show>
      </div>
    </Dialog>
  );
}

interface Part { data: Entry[]; older: string | null; newer: string }
const PART = 100;

/** The session's log, the end first. It is asked for again and again, so that nothing about it goes over the shared stream. */
function Transcript(props: { name: string; started: boolean; by: string | null; link: string; shown: boolean; onStale: () => unknown }) {
  const [entries, setEntries] = createSignal<Entry[]>();
  const [older, setOlder] = createSignal<string | null>(null);
  const [unseen, setUnseen] = createSignal(0);
  const [problem, setProblem] = createSignal<ApiError>();
  let newer: string | undefined;
  let scroller!: HTMLDivElement;
  let over = false;

  const read = (args: object) => call<Part>("session.read", { username: props.name, link_id: props.link, limit: PART, ...args });
  const atEnd = () => scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight < 80;
  const toEnd = () => { scroller.scrollTop = scroller.scrollHeight; };
  const room = new ResizeObserver(() => !unseen() && following && toEnd());
  let following = true;

  const catchUp = async () => {
    for (let more = true; more && !over;) {
      const first = newer === undefined;
      const part = await read(first ? {} : { after: newer });
      if (over) return;
      if (first) setOlder(part.older);
      newer = part.newer;
      more = !first && part.data.length === PART;
      if (part.data.length || first) {
        setEntries((now) => [...(now ?? []), ...part.data]);
        if (following) queueMicrotask(toEnd);
        else setUnseen((n) => n + part.data.length);
      }
    }
    setProblem(undefined);
  };
  let timer: ReturnType<typeof setTimeout>;
  let busy = false;
  const tick = async () => {
    clearTimeout(timer);
    if (busy) return;
    busy = true;
    if (props.shown && document.visibilityState === "visible") {
      await catchUp().catch((e: ApiError) => {
        setProblem(e);
        // Replaced, unlinked or no longer allowed: the page decides whether we stay.
        if (e.code !== "CONNECTION_FAILED") return props.onStale();
      });
    }
    busy = false;
    if (!over) timer = setTimeout(tick, 2000);
  };
  void tick();
  document.addEventListener("visibilitychange", tick);
  onCleanup(() => {
    over = true;
    clearTimeout(timer);
    room.disconnect();
    document.removeEventListener("visibilitychange", tick);
  });

  const showOlder = () => attempt(async () => {
    const part = await read({ before: older() });
    if (over) return;
    const height = scroller.scrollHeight - scroller.scrollTop;
    setEntries((now) => [...part.data, ...now!]);
    setOlder(part.older);
    queueMicrotask(() => (scroller.scrollTop = scroller.scrollHeight - height));
  });

  // A call and its result can arrive far apart, so they are matched here.
  const calls = createMemo(() => new Set((entries() ?? []).filter((e) => e.kind === "call" || e.kind === "command").map((e) => e.tool_id)));
  const results = createMemo(() => {
    const all = new Map<string | null, Entry[]>();
    for (const e of entries() ?? []) if (e.kind === "result") all.set(e.tool_id, [...(all.get(e.tool_id) ?? []), e]);
    return all;
  });
  const listed = createMemo(() => (entries() ?? []).filter((e) => e.kind !== "result" || !calls().has(e.tool_id)));
  /** Commands that follow each other share the row of the first one. */
  const commands = createMemo(() => {
    const groups = new Map<string, Entry[]>();
    let group: Entry[] | undefined;
    for (const e of listed()) {
      if (e.kind !== "command") group = undefined;
      else if (group) group.push(e);
      else groups.set(e.id, group = [e]);
    }
    return groups;
  });
  const rows = createMemo(() => listed().filter((e) => e.kind !== "command" || commands().has(e.id)));
  /** What an agent was started with: the first prompt of a subagent, once the start of the log is here. */
  const birth = createMemo(() => (props.started && !older() ? entries()?.find((e) => e.kind === "prompt") : undefined));
  const full = async (id: string) => {
    const parts: string[] = [];
    let offset: number | null = 0;
    while (offset !== null && !over) {
      const part: Entry = await call("session.entry", { username: props.name, link_id: props.link, id, offset, limit: 8192 });
      parts.push(part.text);
      offset = part.next_offset;
    }
    return parts.join("");
  };

  return (
    <>
      <div class="scroll" tabIndex={0} role="region" aria-label={`Session of ${props.name}`} ref={(e) => { scroller = e; room.observe(e); }} onScroll={() => { if (!scroller.clientHeight) return; following = atEnd(); if (following) setUnseen(0); }}>
        <Show when={entries()} fallback={<Show when={problem()} fallback={<p class="fine">Opening the session</p>}>{(e) => <Failure error={e()} what="session" retry={tick} />}</Show>}>
          <Show when={older()}><button class="link more" onClick={showOlder}>Show earlier</button></Show>
          <ol class="transcript">
            <For each={rows()} fallback={<Empty title="Nothing in this session yet" />}>
              {(e) => (
                <li class={`entry ${e.kind === "notice" ? "event" : e.kind}`}>
                  <Switch>
                    <Match when={e.kind === "prompt"}><p class="byline"><b>{e === birth() ? (props.by ? `${props.by} created ${props.name}` : `Created ${props.name}`) : `Message to ${props.name}`}</b> <Show when={e.at}>{(at) => <Time at={at()} />}</Show></p><Clip entry={e} lines={8} full={full} /></Match>
                    <Match when={e.kind === "command"}><Commands all={commands().get(e.id) ?? [e]} results={results()} full={full} /></Match>
                    <Match when={e.kind === "notice"}><Notice entry={e} full={full} /></Match>
                    <Match when={e.kind === "text"}><Written entry={e} full={full} /></Match>
                    <Match when={e.kind === "thinking"}><details><summary>Thinking</summary><Clip entry={e} lines={40} full={full} /></details></Match>
                    <Match when={e.kind === "call"}><Tool call={e} result={results().get(e.tool_id)?.at(-1)} full={full} /></Match>
                    <Match when={e.kind === "result"}><p class="byline">Result of an earlier call</p><Clip entry={e} lines={5} full={full} /></Match>
                  </Switch>
                </li>
              )}
            </For>
          </ol>
        </Show>
      </div>
      <Show when={unseen()}><button class="unseen" onClick={() => { setUnseen(0); following = true; toEnd(); }}>{unseen()} new below</button></Show>
    </>
  );
}


/** What the agent wrote, as Markdown. */
function Written(props: { entry: Entry; full: (id: string) => Promise<string> }) {
  const [whole, setWhole] = createSignal<string>();
  return (
    <>
      <div class="prose" innerHTML={renderPlain(whole() ?? props.entry.text)} />
      <Show when={props.entry.truncated && whole() === undefined}><button class="link" onClick={() => attempt(async () => setWhole(await props.full(props.entry.id)))}>Show all, {size(props.entry.size)}</button></Show>
    </>
  );
}

/**
 * A program can keep only this many characters of a result, without a word about it.
 * A result of exactly that length was almost certainly cut, so say so instead of "all".
 */
const KEPT = 2000;

/** Text from the log exactly as it is, long ones cut until somebody asks. */
function Clip(props: { entry: Entry; lines: number; full: (id: string) => Promise<string> }) {
  const [open, setOpen] = createSignal(false);
  const [whole, setWhole] = createSignal<string>();
  const text = () => (whole() ?? props.entry.text).replace(/\n+$/, "");
  const short = createMemo(() => props.entry.text.replace(/\n+$/, "").split("\n").slice(0, props.lines).join("\n").slice(0, props.lines * 160));
  const cut = () => props.entry.truncated || short() !== text();
  const clipped = () => props.entry.kind === "result" && props.entry.text.length <= 2 * KEPT && [...props.entry.text].length === KEPT;
  const more = () => (clipped() ? "Show what the log kept" : `Show all, ${props.entry.truncated ? size(props.entry.size) : `${text().split("\n").length} lines`}`);
  const toggle = () => (open() || !props.entry.truncated || whole() !== undefined) ? setOpen(!open()) : attempt(async () => { setWhole(await props.full(props.entry.id)); setOpen(true); });
  return (
    <>
      <pre class="log" classList={{ open: open() }} tabIndex={open() ? 0 : undefined}>{open() ? text() : short()}</pre>
      <Show when={cut()}><button class="link" aria-expanded={open()} onClick={toggle}>{open() ? "Show less" : more()}</button></Show>
      <Show when={clipped() && (open() || !cut())}><small class="clipped">The rest is not in the log: it keeps {KEPT.toLocaleString()} characters of a result.</small></Show>
    </>
  );
}

/** The one line that says what a call is about: a command, a path, a question. */
function gist(text: string) {
  try {
    const input = JSON.parse(text) as Record<string, unknown>;
    if (input && typeof input === "object") return String(Object.values(input).find((v) => typeof v === "string") ?? "").split("\n")[0]!;
  } catch { /* a bare command */ }
  return text.trim().split("\n")[0]!;
}

/** What a person told the program and not the agent. A click shows what the program answered. */
function Commands(props: { all: Entry[]; results: Map<string | null, Entry[]>; full: (id: string) => Promise<string> }) {
  const [open, setOpen] = createSignal<string>();
  const outputs = () => props.all.filter((e) => e.id === open()).flatMap((e) => props.results.get(e.tool_id) ?? []);
  return (
    <>
      <p>
        <For each={props.all}>{(e) => (
          <Show when={props.results.get(e.tool_id)} fallback={<code>{e.text}</code>}>
            <button aria-expanded={open() === e.id} title={open() === e.id ? "Hide the output" : "Show the output"} onClick={() => setOpen(open() === e.id ? undefined : e.id)}><code>{e.text}</code></button>
          </Show>
        )}</For>
      </p>
      <For each={outputs()}>{(r) => <div class="result"><Clip entry={r} lines={12} full={props.full} /></div>}</For>
    </>
  );
}

/** What the program did by itself: one line, and the details for who wants them. */
function Notice(props: { entry: Entry; full: (id: string) => Promise<string> }) {
  const title = () => props.entry.text.split("\n")[0]!;
  const details = () => ({ ...props.entry, text: props.entry.text.slice(title().length + 1) });
  return (
    <Show when={props.entry.truncated || details().text.trim()} fallback={<p>{title()}</p>}>
      <details><summary>{title()}</summary><Clip entry={details()} lines={12} full={props.full} /></details>
    </Show>
  );
}

function Tool(props: { call: Entry; result?: Entry; full: (id: string) => Promise<string> }) {
  const [open, setOpen] = createSignal(false);
  const state = () => (!props.result ? "waiting" : props.result.error ? "failed" : "done");
  return (
    <>
      <button class="call-line" aria-expanded={open()} onClick={() => setOpen(!open())} title={open() ? "Hide the input" : "Show the whole input"}>
        <b>{props.call.tool}</b> <code>{gist(props.call.text)}</code> <small classList={{ problem: state() === "failed" }}>{state() === "done" ? <Show when={props.call.at}>{(at) => <Time at={at()} />}</Show> : state() === "failed" ? "failed" : "no result yet"}</small>
      </button>
      <Show when={open()}><Clip entry={props.call} lines={40} full={props.full} /></Show>
      <Show when={props.result?.text.trim() ? props.result : undefined} keyed>{(r) => <div class="result"><Clip entry={r} lines={4} full={props.full} /></div>}</Show>
    </>
  );
}
