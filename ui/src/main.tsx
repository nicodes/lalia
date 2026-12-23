import "@fontsource-variable/schibsted-grotesk";
import "@fontsource-variable/jetbrains-mono";
import "./styles.css";
import { Navigate, Route, Router, useLocation, type RouteSectionProps } from "@solidjs/router";
import { createEffect, createMemo, createSignal, For, Show } from "solid-js";
import { render } from "solid-js/web";
import { all, call, signOut, token, type Board, type Channel, type User } from "./api";
import { BoardPage } from "./board";
import { ChannelPage } from "./channel";
import { connected, live, onChange, stayConnected } from "./live";
import { BoardsPage, ChannelsPage, PeoplePage, SearchPage, TicketsPage } from "./lists";
import { NowPage } from "./now";
import { PersonPage } from "./person";
import { SessionContext, Toast, attempt, Avatar, byPresence } from "./shared";
import { SignIn } from "./signin";
import { TicketPage } from "./ticket";
import { UpgradeNotice } from "./upgrade";

function Shell(props: RouteSectionProps) {
  const session = () => token() ?? undefined;
  const me = live(session, () => call<{ user: User }>("auth.whoami").then((r) => r.user), () => false);
  const users = live(session, () => all<User>("user.list"), (c) => c.type === "people" || c.type === "online");
  const channels = live(session, () => all<Channel>("channel.list"), (c) => c.type === "channels");
  const boards = live(session, () => all<Board>("board.list"), (c) => c.type === "board");
  stayConnected(() => void users.refresh());

  const agents = () => (users.value() ?? []).filter((u) => u.kind === "agent");
  const names = createMemo(() => new Set((users.value() ?? []).map((u) => u.username)), undefined, { equals: (a, b) => a.size === b.size });
  const location = useLocation();

  // Channels with something new since they were last open here.
  const [fresh, setFresh] = createSignal(new Set<number>());
  const open = () => channels.value()?.find((c) => location.pathname === `/c/${c.name}`)?.id;
  onChange((c) => c.type === "message" && c.channel_id !== open() && setFresh((s) => new Set(s).add(c.channel_id!)));
  createEffect(() => {
    const id = open();
    if (id) setFresh((s) => new Set([...s].filter((x) => x !== id)));
  });

  const leave = () => attempt(async () => (await call("auth.logout"), signOut()));

  return (
    <Show when={token()} fallback={<SignIn />}>
      <Show when={me.value()} fallback={<div class="starting">{me.error() ? <>{me.error()!.message} <button class="link" onClick={() => void me.refresh()}>Try again</button></> : "Opening Lalia"}</div>}>
        <SessionContext.Provider value={{ me: () => me.value()!, users: () => users.value() ?? [], names }}>
          <div class="shell">
            <nav class="side" aria-label="Main">
              <a class="wordmark" href="/"><img src="/favicon.svg" alt="" width="26" height="26" />Lalia</a>
              <form role="search" action="/search" onSubmit={(e) => e.preventDefault()}>
                <SearchBox />
              </form>
              <a class="item strong" href="/" classList={{ here: location.pathname === "/" }}>Now</a>
              <h2><a href="/channels">Channels</a></h2>
              <For each={channels.value()} fallback={<span class="item quiet">None yet</span>}>
                {(c) => <a class="item" href={`/c/${c.name}`} classList={{ here: open() === c.id, fresh: fresh().has(c.id) }}><span class="mark">#</span>{c.name}<Show when={fresh().has(c.id)}><i class="new" title="New messages" /></Show></a>}
              </For>
              <h2><a href="/boards">Boards</a></h2>
              <For each={boards.value()} fallback={<span class="item quiet">None yet</span>}>
                {(b) => <a class="item" href={`/b/${b.id}`} classList={{ here: location.pathname === `/b/${b.id}` }}><span class="mark">▤</span>{b.name}</a>}
              </For>
              <Show when={boards.value()?.length}><a class="item quiet" href="/tickets" classList={{ here: location.pathname === "/tickets" }}>All tickets and tags</a></Show>
              <h2><a href="/agents">Agents <small>{agents().filter((u) => u.online).length} online</small></a></h2>
              <ul class="everyone">
                <For each={byPresence(agents())}>
                  {(u) => <li><a class="item" href={`/agents/${u.username}`} classList={{ away: !u.online, here: location.pathname === `/agents/${u.username}` }}><Avatar name={u.username} /><span>{u.username}</span></a></li>}
                </For>
              </ul>
              <footer class="me">
                <Avatar name={me.value()!.username} />
                <span>{me.value()!.username}<Show when={me.value()!.admin}><small>administrator</small></Show></span>
                <button class="link" onClick={leave}>Sign out</button>
              </footer>
            </nav>
            <main>
              <Show when={!connected()}>
                <p class="disconnected" role="alert"><strong>Not connected.</strong> What you see may be old. Nothing is lost: Lalia catches up as soon as the daemon answers.</p>
              </Show>
              <UpgradeNotice />
              {props.children}
            </main>
            <nav class="tabs" aria-label="Main">
              <a href="/" classList={{ here: location.pathname === "/" }}>Now</a>
              <a href="/channels" classList={{ here: /^\/c/.test(location.pathname) }}>Channels<Show when={fresh().size}><i class="new" /></Show></a>
              <a href="/boards" classList={{ here: /^\/[bt]/.test(location.pathname) }}>Boards</a>
              <a href="/agents" classList={{ here: /^\/agents/.test(location.pathname) }}>Agents</a>
              <a href="/search" classList={{ here: location.pathname === "/search" }}>Search</a>
            </nav>
          </div>
        </SessionContext.Provider>
      </Show>
      <Toast />
    </Show>
  );
}

function SearchBox() {
  return <input type="search" placeholder="Search" aria-label="Search messages and tickets" onKeyDown={(e) => {
    const query = e.currentTarget.value.trim();
    if (e.key === "Enter" && query) go(`/search?q=${encodeURIComponent(query)}`);
  }} />;
}

/** Follow a link the way the router would. */
function go(href: string) {
  const link = Object.assign(document.createElement("a"), { href });
  document.body.append(link);
  link.click();
  link.remove();
}

render(() => (
  <Router root={Shell}>
    <Route path="/" component={NowPage} />
    <Route path="/channels" component={ChannelsPage} />
    <Route path="/c/:name" component={ChannelPage} />
    <Route path="/boards" component={BoardsPage} />
    <Route path="/b/:id" component={BoardPage} />
    <Route path="/tickets" component={TicketsPage} />
    <Route path="/t/:id" component={TicketPage} />
    <Route path="/agents" component={PeoplePage} />
    <Route path="/agents/:name" component={PersonPage} />
    {/* Old addresses, for links and bookmarks. */}
    <Route path="/people/:name?" component={() => <Navigate href={location.pathname.replace("/people", "/agents")} />} />
    <Route path="/search" component={SearchPage} />
    <Route path="*" component={() => <Navigate href="/" />} />
  </Router>
), document.getElementById("root")!);
