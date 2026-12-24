/** The list on the left: every channel, board and agent. A phone shows the same one from its menu button. */
import { useLocation } from "@solidjs/router";
import { createEffect, createMemo, createSignal, For, on, onCleanup, Show, untrack, type JSX } from "solid-js";
import { all, type Board, type Channel, type Chat, type User } from "./api";
import { live } from "./live";
import { agentDetails, AgentDot, sayState, stateOf, useSession } from "./shared";
import { analyticsHref } from "./stats";
import { arrange, builtInFirst } from "./tree";

/** Marks the link to the open page, for the eye and for a screen reader. */
const useCurrent = () => {
  const location = useLocation();
  return (path: string) => (location.pathname === path || location.pathname.startsWith(`${path}/`) ? "page" as const : undefined);
};

export function Side(props: { channels?: Channel[]; boards?: Board[]; fresh: Set<number>; /** Unread direct messages, by agent. */ waiting: Map<string, number>; children: JSX.Element; onLeave: () => void }) {
  const { me, users, talks, mentions } = useSession();
  const current = useCurrent();
  const location = useLocation();
  const analytics = () => analyticsHref("/analytics", location.pathname.replace(/\/$/, "").endsWith("/analytics") ? location.search : "");
  const agents = () => users().filter((u) => u.kind === "agent");
  const others = () => users().filter((u) => u.kind === "human" && u.username !== me().username);
  const oldChannels = live(() => 1, () => all<Channel>("channel.list", { archived: true }), (c) => c.type === "channels");
  const oldBoards = live(() => 1, () => all<Board>("board.list", { archived: true }), (c) => c.type === "board");

  const channel = (c: Channel) => (
    <li><a class="item" href={`/c/${c.name}`} aria-current={current(`/c/${c.name}`)} classList={{ fresh: props.fresh.has(c.id) }} title={c.topic || undefined}>
      <span class="mark">#</span>{c.name}<Show when={props.fresh.has(c.id)}><i class="new" role="img" aria-label="New messages" title="New messages" /></Show>
    </a></li>
  );
  const board = (b: Board) => <li><a class="item" href={`/b/${b.id}`} aria-current={current(`/b/${b.id}`)} title={b.description || undefined}><span class="mark">▤</span>{b.name}</a></li>;

  /** The conversations worth a line: the last ones, the open one, and each with something unread. */
  const near = (c: Chat) => talks()!.indexOf(c) < RECENT || props.waiting.has(c.with) || !!current(`/d/${c.with}`);
  const talk = (c: Chat) => {
    const agent = () => users().find((u) => u.username === c.with);
    return (
      <li classList={{ waits: props.waiting.has(c.with) }}><a class="item" href={`/d/${c.with}`} aria-current={current(`/d/${c.with}`)} classList={{ fresh: props.waiting.has(c.with) }}>
        <Show when={agent()}>{(u) => <AgentDot user={u()} />}</Show><span>{c.with}</span><Show when={props.waiting.get(c.with)}>{(count) => <Unread count={count()} />}</Show>
      </a></li>
    );
  };

  return (
    <>
      <a class="item wordmark" href="/" aria-current={current("/")} title="What your agents are doing now"><img src="/favicon.svg" alt="" width="26" height="26" />Lalia</a>
      {props.children}
      <Show when={me().kind === "human"}>
        <a class="item" href="/inbox" aria-current={current("/inbox")} classList={{ fresh: !!mentions() }}>
          Inbox<Show when={mentions()}>{(count) => <Unread count={count()} kind="mention" />}</Show>
        </a>
      </Show>
      <Show when={talks()?.length}>
        <h2>Direct messages</h2>
        <ul class="talks">
          <For each={talks()!.filter(near)}>{talk}</For>
          <Show when={talks()!.some((c) => !near(c))}>
            <Fold label={`${talks()!.filter((c) => !near(c)).length} older`} what="older conversations" current={false}><For each={talks()!.filter((c) => !near(c))}>{talk}</For></Fold>
          </Show>
        </ul>
      </Show>
      <h2>Channels</h2>
      <ul>
        <For each={props.channels && builtInFirst(props.channels)} fallback={<Show when={props.channels}><li class="item quiet">None yet</li></Show>}>{channel}</For>
        <Show when={oldChannels.value()?.length}>
          <Fold label={`${oldChannels.value()!.length} archived`} what="archived channels" current={oldChannels.value()!.some((c) => current(`/c/${c.name}`))}><For each={oldChannels.value()}>{channel}</For></Fold>
        </Show>
      </ul>
      <h2>Boards</h2>
      <ul>
        <li><a class="item quiet" href="/boards" aria-current={current("/boards")}>All boards tickets</a></li>
        <li><a class="item quiet" href={analytics()} aria-current={current("/analytics")}>All boards analytics</a></li>
        <For each={props.boards} fallback={<Show when={props.boards}><li class="item quiet">None yet</li></Show>}>{board}</For>
        <Show when={oldBoards.value()?.length}>
          <Fold label={`${oldBoards.value()!.length} archived`} what="archived boards" current={oldBoards.value()!.some((b) => current(`/b/${b.id}`))}><For each={oldBoards.value()}>{board}</For></Fold>
        </Show>
        <Show when={props.boards?.length || oldBoards.value()?.length}><li><a class="item quiet" href="/tickets" aria-current={current("/tickets")}>All tickets and tags</a></li></Show>
      </ul>
      <Show when={agents().length} fallback={<><h2>Agents</h2><p class="item quiet">None yet</p></>}><AgentTree agents={agents()} /></Show>
      <Show when={others().length}>
        <ul class="others">
          <Fold label={`${others().length} other ${others().length === 1 ? "person" : "people"}`} current={others().some((u) => current(`/a/${u.username}`))}>
            <For each={others()}>{(u) => <li><a class="item" href={`/a/${u.username}`} aria-current={current(`/a/${u.username}`)}>{u.username}</a></li>}</For>
          </Fold>
        </ul>
      </Show>
      <footer class="me">
        <a class="item" href={`/a/${me().username}`} aria-current={current(`/a/${me().username}`)} title="Your page"><span>{me().username}<Show when={me().admin}><small>administrator</small></Show></span></a>
        <button class="link" onClick={props.onLeave}>Sign out</button>
      </footer>
    </>
  );
}

/** How many conversations are always in the list. */
const RECENT = 5;

/** The number of unread items in a person's inbox or conversation. */
export const Unread = (props: { count: number; kind?: "mention" }) => <b class="unread" role="img" aria-label={`${props.count} unread ${props.kind ?? "direct message"}${props.count === 1 ? "" : "s"}`}>{props.count > 99 ? "99+" : props.count}</b>;

/** One quiet line for what is out of the way, which opens it in place. */
function Fold(props: { label: string; what?: string; current: boolean; children: JSX.Element }) {
  const [open, setOpen] = createSignal(false);
  return (
    <>
      <li><button class="item quiet fold" classList={{ holds: props.current && !open() }} aria-expanded={open()} aria-label={props.what && `${parseInt(props.label)} ${props.what}`} onClick={() => setOpen(!open())}>{props.label}</button></li>
      <Show when={open()}>{props.children}</Show>
    </>
  );
}

/** How long the order stays as it is after the pointer moved over the list, so that nothing moves away under it. */
const HOLD = 2500;

/** Whether the list has the offline agents too. The browser remembers it. */
const OFFLINE = "lalia.offline";
const [offline, setOffline] = createSignal(localStorage.getItem(OFFLINE) === "shown");
const toggle = () => {
  if (setOffline(!offline())) localStorage.setItem(OFFLINE, "shown");
  else localStorage.removeItem(OFFLINE);
};

function AgentTree(props: { agents: User[] }) {
  const current = useCurrent();
  const open = createMemo(() => props.agents.find((u) => current(`/a/${u.username}`))?.username);
  const online = () => props.agents.filter((u) => u.online).length;
  const byName = createMemo(() => new Map(props.agents.map((u) => [u.username, u])));
  let list!: HTMLUListElement;
  let button: HTMLButtonElement | undefined;

  // The dots change at once. The order follows when nobody is pointing at it.
  const now = createMemo(() => ({ open: open(), agents: props.agents.map((u) => ({ username: u.username, state: stateOf(u), started_by: u.started_by, since: (u.online && u.state_since) || u.last_seen_at })) }));
  const [settled, setSettled] = createSignal(untrack(now));
  const rows = createMemo(() => new Map(arrange(settled().agents, offline(), settled().open).map((r) => [r.username, r])));
  let heldUntil = 0;
  let timer: ReturnType<typeof setTimeout> | undefined;
  const hold = () => { heldUntil = Date.now() + HOLD; };
  const settle = () => {
    clearTimeout(timer);
    const wait = heldUntil - Date.now();
    if (wait > 0) timer = setTimeout(settle, wait);
    else keepPlace(() => setSettled(now()));
  };
  // Later, because inside an effect the page would change only after we measured it.
  createEffect(on(now, () => queueMicrotask(settle), { defer: true }));
  onCleanup(() => clearTimeout(timer));

  /** Change the rows, and leave what somebody reads, and what has the focus, where it is. */
  const keepPlace = (change: () => void) => {
    const scroller = list.closest<HTMLElement>(".side")!;
    const tops = () => new Map([...list.children].map((e) => [(e as HTMLElement).dataset.key!, e.getBoundingClientRect().top]));
    const before = tops();
    const focused = list.contains(document.activeElement) ? document.activeElement as HTMLElement : undefined;
    change();

    const view = scroller.getBoundingClientRect();
    if (Math.min(...before.values()) < view.top) {
      // Most rows in view moved by the same distance: scroll by it, and only the changed ones move.
      const moved = new Map<number, number>();
      for (const [key, top] of tops()) {
        const was = before.get(key);
        if (was !== undefined && was >= view.top && was < view.bottom) moved.set(top - was, (moved.get(top - was) ?? 0) + 1);
      }
      scroller.scrollTop += [...moved].toSorted((a, b) => b[1] - a[1])[0]?.[0] ?? 0;
    }
    if (focused && document.activeElement !== focused) {
      // An agent that went offline left the list: the button brings it back.
      (focused.isConnected ? focused : button)?.focus({ preventScroll: true });
    }
    if (matchMedia("(prefers-reduced-motion: reduce)").matches) return;
    const after = tops();
    for (const e of list.children) {
      const key = (e as HTMLElement).dataset.key!;
      const by = (before.get(key) ?? NaN) - after.get(key)!;
      if (by) e.animate(Number.isNaN(by) ? [{ opacity: 0 }, {}] : [{ transform: `translateY(${by}px)` }, {}], { duration: 220, easing: "ease-out" });
    }
  };

  return (
    <>
      <div class="heading">
        <h2>Agents</h2>
        <small>{online()} online</small>
        <Show when={online() < props.agents.length}><button ref={button} onClick={toggle}>{offline() ? "Hide offline" : "Show offline"}</button></Show>
      </div>
      <Show when={!online() && !offline()}><p class="item quiet">All agents are offline</p></Show>
      <ul class="tree" ref={list} onPointerMove={hold} onWheel={hold} onTouchMove={hold}>
        <For each={[...rows().keys()]}>
          {(name) => {
            // The row leaves the map just before it leaves the page.
            const depth = createMemo<number>((last) => rows().get(name)?.depth ?? last, 0);
            const user = createMemo<User>((last) => byName().get(name) ?? last!);
            const details = createMemo(() => agentDetails(user()));
            return (
              <li data-key={name} aria-level={depth() + 1} style={{ "--depth": Math.min(depth(), 6) }}>
                <a class="item" classList={{ away: stateOf(user()) === "offline" }} href={`/a/${name}`} aria-current={current(`/a/${name}`)}
                  title={[`${name}: ${sayState(user())}`, details().join(" "), user().suspended && "suspended"].filter(Boolean).join(", ")}>
                  <AgentDot user={user()} /><span class="name">{name}</span>
                  <Show when={details().length}>
                    <span class="model">{details()[0]}<Show when={details()[1]}>{(model) => <>{" "}<span>{model()}</span></>}</Show></span>
                  </Show>
                </a>
              </li>
            );
          }}
        </For>
      </ul>
    </>
  );
}
