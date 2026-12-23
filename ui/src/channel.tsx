import { A, useNavigate, useParams, useSearchParams } from "@solidjs/router";
import { createEffect, createMemo, createSignal, For, on, onCleanup, Show } from "solid-js";
import { ApiError, call, type Channel, type Message, type Page, type User } from "./api";
import { toMessage } from "./links";
import { Files } from "./files";
import { live, onChange } from "./live";
import { extend, follow, holds, join, quotes, type Range } from "./range";
import { Actions, ArchivedNote, attempt, Avatar, Dot, Empty, Failure, Markdown, Menu, point, stateOf, STATES, Time, useSession } from "./shared";

const PAGE = 50;

export function ChannelPage() {
  const params = useParams<{ name: string; message?: string }>();
  const [search] = useSearchParams<{ m?: string }>();
  const navigate = useNavigate();
  /** What the address leads to. The message decides the channel, which may have another name by now. */
  const [place, setPlace] = createSignal<{ name: string; message?: number; missing?: string }>();
  const channel = live(() => place()?.name, (name) => call<Channel>("channel.view", { channel: name }), (c) => c.type === "channels");
  const [range, setRange] = createSignal<Range>();
  const messages = () => range()?.messages;
  /** The message of the address, while the daemon could not say what it is. */
  const [unknown, setUnknown] = createSignal<string>();
  let scroller!: HTMLDivElement;

  const id = createMemo(() => channel.value()?.id);
  const atEnd = () => scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight < 80;
  const toEnd = () => queueMicrotask(() => (scroller.scrollTop = scroller.scrollHeight));
  // A notice above takes room; keep the newest message in sight.
  const room = new ResizeObserver(() => atEnd() && toEnd());
  onCleanup(() => room.disconnect());
  const list = (args: object) => call<Page<Message>>("message.list", { channel: String(id()), limit: PAGE, full: true, ...args });

  // Answers can arrive late and in any order. Two rules keep them apart:
  // an answer counts only in the view it was asked for, and it joins the range by message ID.
  let turn = 0;
  /** The view: a channel and an address. */
  const view = () => `${turn}/${id()}`;
  // Counts redactions, so that text fetched before one is never shown after it.
  let redactions = 0;
  const steady = async <T,>(fetch: () => Promise<T>, same: () => unknown = () => redactions): Promise<T> => {
    for (;;) {
      const before = same();
      const found = await fetch();
      if (before === same()) return found;
    }
  };
  /** For what every view needs: ask again if the view changed meanwhile. */
  const current = <T,>(fetch: () => Promise<T>) => steady(fetch, () => `${redactions}/${view()}`);

  /** What came live while an answer was on its way, which may be older. */
  const fresh = new Map<number, Message>();
  let asking = 0;
  const meanwhile = async <T,>(work: () => Promise<T>) => {
    asking++;
    try {
      return await work();
    } finally {
      if (!--asking) fresh.clear();
    }
  };
  const put = (next: Range) => setRange(join(next, [...fresh.values()]));

  /** Where the messages end that surely have no gap before them, until a catch-up succeeds. */
  let resume: number | undefined;
  let failed = false;
  let loading: Promise<boolean> | undefined;
  /** Show the newest messages, or the ones around a message somebody linked to. Says whether it did. */
  const load = (around?: number) => (loading = meanwhile(async () => {
    const mine = view();
    const found = await attempt(() => steady(async () => {
      const before = await list(around ? { before: around + 1 } : {});
      const after = around ? await list({ after: around, order: "asc" }) : undefined;
      return { messages: [...before.data.reverse(), ...(after?.data ?? [])], earlier: !!before.next_cursor, later: !!after?.next_cursor };
    }));
    if (mine !== view()) return false;
    failed = !found;
    if (!found) return false;
    resume = undefined;
    put(found);
    return true;
  }));

  /** Bring the view to what its address says. */
  const show = async () => {
    const [to, mine] = [place(), view()];
    if (!id() || !to) return;
    if (!to.message) return void ((!range() || range()!.later) && await load() && mine === view() && toEnd());
    if (!messages()?.some((m) => m.id === to.message) && !(await load(to.message))) return;
    if (mine === view()) point(`message-${to.message}`);
  };

  const resolve = async () => {
    const [name, message, mine] = [params.name, params.message, turn];
    setUnknown(undefined);
    const wanted = Number(message);
    if (!message || messages()?.some((m) => m.id === wanted && m.channel === name)) return setPlace({ name, message: message ? wanted : undefined });
    const found = await call<Message>("message.view", { id: wanted }).catch((e: ApiError) => e);
    if (mine !== turn) return;
    if (found instanceof ApiError) return found.code === "NOT_FOUND" || found.code === "INVALID_INPUT" ? setPlace({ name, missing: message }) : setUnknown(message);
    if (found.channel !== name) return navigate(toMessage(found.channel, wanted), { replace: true });
    setPlace({ name, message: wanted });
  };

  createEffect(on(() => [params.name, params.message, search.m] as const, ([name, message, old]) => {
    turn++;
    failed = false;
    // The form of older links.
    if (!message && old) return navigate(toMessage(name, Number(old)), { replace: true });
    void resolve();
  }));
  createEffect(on(() => [id(), place()] as const, ([now], before) => {
    if (before?.[0] !== now) setRange(undefined);
    void show();
  }));

  /** Fetch what is on screen again, quotes included, and what came after it, without moving anybody who is reading back. */
  const catchUp = () => meanwhile(async () => {
    const found = await current(async () => {
      const now = range();
      if (!id() || !now) return;
      const shown: Message[] = [];
      for (let before = (messages()!.at(-1)?.id ?? 0) + 1; before > (messages()![0]?.id ?? before);) {
        const page = await list({ before });
        shown.push(...page.data);
        if (!page.next_cursor) break;
        before = page.data.at(-1)!.id;
      }
      resume ??= messages()!.at(-1)?.id;
      return { shown: shown.filter((m) => now.messages.some((n) => n.id === m.id)), newer: now.later ? undefined : await list({ ...(resume ? { after: resume } : {}), order: "asc" }) };
    }).catch(() => undefined);
    if (!found || !range()) return;
    const [end, more] = [atEnd() && !place()?.message, !!found.newer?.next_cursor];
    resume = undefined;
    // Somebody who follows the channel wants its newest messages, not the ones they missed first.
    if (more && end) return void (await load() && toEnd());
    const joined = join(range()!, found.shown);
    put(found.newer ? follow(joined, found.newer.data, more) : joined);
    if (end) toEnd();
  });

  onChange(async (change) => {
    if (change.type === "redacted") {
      redactions++;
      fresh.clear();
      return catchUp();
    }
    if (change.type === "hello") {
      if (unknown()) return resolve();
      // What was asked before the connection was there can miss what was written in between.
      await loading;
      return failed ? show() : catchUp();
    }
    if (change.type !== "message" || change.channel_id !== id()) return;
    const matters = () => asking || (range() && (holds(range()!, change.id!) || quotes(range()!, change.id!)));
    if (!matters()) return;
    const message = await current(() => call<Message>("message.view", { id: change.id })).catch(() => undefined);
    if (!message || message.channel_id !== id()) return;
    if (asking) fresh.set(message.id, message);
    if (!range()) return;
    const [end, last] = [atEnd(), messages()!.at(-1)?.id];
    setRange(join(range()!, [message]));
    if (end && messages()!.at(-1)?.id !== last) toEnd();
  });

  const loadEarlier = () => attempt(() => meanwhile(async () => {
    const mine = view();
    const page = await steady(() => list({ before: messages()![0]!.id }));
    if (mine !== view()) return;
    const height = scroller.scrollHeight - scroller.scrollTop;
    put(extend(range()!, page.data, !!page.next_cursor));
    queueMicrotask(() => (scroller.scrollTop = scroller.scrollHeight - height));
  }));

  return (
    <Show when={!channel.error()} fallback={<Failure error={channel.error()!} what="channel" retry={channel.refresh} />}>
      <header class="bar">
        <h1><span class="mark">#</span>{channel.value()?.name ?? params.name}</h1>
        <p>{channel.value()?.topic}</p>
        <Show when={channel.value()?.members?.length || channel.value()?.subscribers?.length}><Members names={channel.value()!.members ?? []} subscribers={channel.value()!.subscribers ?? []} /></Show>
      </header>
      <Show when={place()?.missing}>{(m) => <p class="notice archived-note">There is no message {m()}.</p>}</Show>
      <Show when={unknown()}>{(m) => <p class="notice archived-note"><span>Message {m()} did not load. Lalia tries again when the connection is back.</span><button class="link" onClick={resolve}>Try again</button></p>}</Show>
      <div class="scroll" ref={(e) => { room.disconnect(); room.observe(scroller = e); }}>
        <Show when={range()?.earlier}><button class="link more" onClick={loadEarlier}>Show earlier messages</button></Show>
        <Show when={messages()}>
          {(all) => (
            <ol class="messages">
              <For each={all()} fallback={<Empty title="Nothing here yet"></Empty>}>
                {(m, i) => <Row message={m} previous={all()[i() - 1]} onJump={(target) => (params.message === String(target) ? void show() : navigate(toMessage(channel.value()!.name, target)))} />}
              </For>
            </ol>
          )}
        </Show>
        <Show when={range()?.later}><button class="link more" onClick={() => (params.message ? navigate(`/c/${params.name}`) : void show())}>Go to the newest messages</button></Show>
      </div>
      <Show when={channel.value()?.archived_at}>{(at) => <ArchivedNote what="channel" at={at()} />}</Show>
    </Show>
  );
}

/** Who is in the channel: the agents that `@here` reaches. The built-in channel names no members, because each agent is in it. */
function Members(props: { names: string[]; subscribers: string[] }) {
  const { users } = useSession();
  const among = (names: string[]) => users().filter((u) => names.includes(u.username)).toSorted((a, b) => STATES.indexOf(stateOf(a)) - STATES.indexOf(stateOf(b)) || a.username.localeCompare(b.username, undefined, { numeric: true }));
  const online = () => among(props.names).filter((u) => u.online).length;
  const outside = () => among(props.subscribers.filter((name) => !props.names.includes(name)));
  const row = (u: User, subscribed = false) => (
    <A href={`/a/${u.username}`}>
      <Dot state={stateOf(u)} /><span>{u.username}<Show when={subscribed}> <span class="hears">subscribed</span></Show></span>
      <small>{stateOf(u)}</small>
    </A>
  );
  return (
    <div class="members">
      <Show when={props.names.length} fallback={
        <Menu label="Agents that subscribed to this channel" face={`${props.subscribers.length} subscribed`}>
          <p class="fine">These agents hear about each message.</p>
          <For each={among(props.subscribers)}>{(u) => row(u)}</For>
        </Menu>
      }>
        <Menu label="Agents in this channel" face={<>{props.names.length} {props.names.length === 1 ? "member" : "members"}<span>, {online()} online</span></>}>
          <p class="fine"><code>@here</code> reaches these agents.</p>
          <For each={among(props.names)}>{(u) => row(u, props.subscribers.includes(u.username))}</For>
          <Show when={outside().length}>
            <p class="fine apart">Not members, but subscribed</p>
            <For each={outside()}>{(u) => row(u)}</For>
          </Show>
        </Menu>
      </Show>
    </div>
  );
}

const plain = (text: string) => text.replace(/[*_`#>\n]+/g, " ").replace(/ {2,}/g, " ").trim();

function Row(props: { message: Message; previous?: Message; onJump: (id: number) => void }) {
  const { me } = useSession();
  const m = () => props.message;
  const day = (message: Message) => new Date(message.created_at).toDateString();
  const newDay = () => !props.previous || day(props.previous) !== day(m());
  /** Follows on from the same author, so it needs no name of its own. */
  const joined = () => !newDay() && !m().reply_to && props.previous!.author === m().author && Date.parse(m().created_at) - Date.parse(props.previous!.created_at) < 5 * 60_000;

  return (
    <>
      <Show when={newDay()}><li class="day"><span>{new Date(m().created_at).toLocaleDateString([], { weekday: "long", day: "numeric", month: "long" })}</span></li></Show>
      <li class="message" classList={{ joined: joined() }} id={`message-${m().id}`}>
        <Show when={!joined()}><Avatar name={m().author} /></Show>
        <div class="message-body">
          <Show when={!joined()}><p class="byline"><b>{m().author}</b> <Time at={m().created_at} href={toMessage(m().channel, m().id)} /></p></Show>
          <Show when={m().reply_to}>
            {(q) => (
              <button class="quote" onClick={() => props.onJump(q().id)} title="Go to this message">
                <b>{q().author}</b> {q().state === "deleted" ? "This message was deleted" : plain(q().body)}
              </button>
            )}
          </Show>
          <Show when={!m().deleted_at || m().redacted_at} fallback={<p class="gone">This message was deleted.</p>}>
            <Markdown text={m().body || (m().redacted_at ? "[redacted by an administrator]" : "")} />
            <Files files={m().files} />
            <Show when={m().edited_at && !m().redacted_at}><small class="edited" title={new Date(m().edited_at!).toLocaleString()}>edited</small></Show>
          </Show>
        </div>
        <Actions path={toMessage(m().channel, m().id)} kind="message" id={m().id} redact={!m().redacted_at && me().kind === "human" && me().admin} />
      </li>
    </>
  );
}
