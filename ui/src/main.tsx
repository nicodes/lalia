import "@fontsource-variable/schibsted-grotesk";
import "@fontsource-variable/jetbrains-mono";
import "./styles.css";
import { Navigate, Route, Router, useLocation, type RouteSectionProps } from "@solidjs/router";
import { createEffect, createMemo, createSignal, on, onCleanup, Show, untrack } from "solid-js";
import { render } from "solid-js/web";
import { all, call, chats, countMentions, signOut, token, type Board, type Channel, type User } from "./api";
import { AllBoardsPage } from "./all-boards";
import { AllBoardsAnalyticsPage, AnalyticsPage } from "./analytics";
import { BoardPage } from "./board";
import { ChannelPage } from "./channel";
import { DirectPage } from "./direct";
import { InboxPage } from "./inbox";
import { connected, live, onChange, stayConnected } from "./live";
import { SearchPage, TicketsPage } from "./lists";
import { NowPage } from "./now";
import { PersonPage } from "./person";
import { SessionContext, Toast, attempt } from "./shared";
import { Side, Unread } from "./side";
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

  const names = createMemo(() => new Set((users.value() ?? []).map((u) => u.username)), undefined, { equals: (a, b) => a.size === b.size });
  const location = useLocation();

  // Channels with something new since they were last open here.
  const [fresh, setFresh] = createSignal(new Set<number>());
  const open = () => {
    const [, kind, name] = location.pathname.split("/");
    return kind === "c" ? channels.value()?.find((c) => c.name === name)?.id : undefined;
  };
  onChange((c) => c.type === "message" && !c.reaction && c.channel_id !== open() && setFresh((s) => new Set(s).add(c.channel_id!)));
  createEffect(() => {
    const id = open();
    if (id) setFresh((s) => new Set([...s].filter((x) => x !== id)));
  });

  const person = () => me.value()?.kind === "human" ? session() : undefined;
  const talks = live(person, async () => (await chats()).map((c) => ({ ...c, id: c.with })), (c) => c.type === "direct");
  const notices = live(person, countMentions, (c) => c.type === "inbox");
  const mentions = () => notices.value()?.unread ?? 0;
  /** How many are unread, by agent. A new one counts after a moment, because an open conversation marks it as read at once. */
  const [waiting, setWaiting] = createSignal(new Map<string, number>());
  const total = () => [...waiting().values()].reduce((sum, n) => sum + n, 0);
  createEffect(() => {
    const next = new Map((talks.value() ?? []).filter((c) => c.unread).map((c) => [c.with, c.unread]));
    const more = [...next].some(([name, n]) => n > (untrack(waiting).get(name) ?? 0));
    const timer = setTimeout(() => setWaiting(next), more ? 500 : 0);
    onCleanup(() => clearTimeout(timer));
  });
  createEffect(() => {
    const unread = total() + mentions();
    document.title = unread ? `(${unread}) Lalia` : "Lalia";
  });

  // On a phone the list covers the page until somebody chooses from it.
  const [menu, setMenu] = createSignal(false);
  let side!: HTMLElement;
  let opener!: HTMLButtonElement;
  const show = () => { setMenu(true); side.focus(); };
  const close = (back = false) => { if (menu()) { setMenu(false); if (back) opener.focus(); } };
  createEffect(on(() => location.pathname + location.search, () => close(), { defer: true }));
  const wide = matchMedia("(min-width: 801px)");
  const widened = () => wide.matches && close();
  wide.addEventListener("change", widened);
  onCleanup(() => wide.removeEventListener("change", widened));

  const leave = () => attempt(async () => (await call("auth.logout"), signOut()));

  return (
    <Show when={token()} fallback={<SignIn />}>
      <Show when={me.value()} fallback={<div class="starting">{me.error() ? <>{me.error()!.message} <button class="link" onClick={() => void me.refresh()}>Try again</button></> : "Opening Lalia"}</div>}>
        <SessionContext.Provider value={{ me: () => me.value()!, users: () => users.value() ?? [], names, mentions, talks: talks.value, talksError: talks.error, refreshTalks: talks.refresh, covered: menu }}>
          <div class="shell" classList={{ "menu-open": menu() }} onKeyDown={(e) => e.key === "Escape" && menu() && close(true)}>
            <nav class="side" id="menu" aria-label="Main" ref={side} tabIndex={-1} onClick={(e) => (e.target as Element).closest("a") && close()}>
              <Side channels={channels.value()} boards={boards.value()} fresh={fresh()} waiting={waiting()} onLeave={leave}>
                <form role="search" action="/search" onSubmit={(e) => e.preventDefault()}>
                  <SearchBox />
                </form>
              </Side>
            </nav>
            <main inert={menu()}>
              <Show when={!connected()}>
                <p class="disconnected" role="alert"><strong>Not connected.</strong> What you see may be old. Nothing is lost: Lalia catches up as soon as the daemon answers.</p>
              </Show>
              <UpgradeNotice />
              {props.children}
            </main>
            <nav class="tabs" aria-label="Phone">
              <button aria-expanded={menu()} aria-controls="menu" onClick={() => (menu() ? close(true) : show())} ref={opener}>
                <span aria-hidden="true">{menu() ? "✕" : "☰"}</span>{menu() ? "Close" : "Menu"}<Show when={!menu()}>
                  <Show when={total()} fallback={<Show when={fresh().size}><i class="new" role="img" aria-label="New messages" /></Show>}><Unread count={total()} /></Show>
                </Show>
              </button>
              <a href="/" aria-current={location.pathname === "/" ? "page" : undefined} onClick={() => close()}><img src="/favicon.svg" alt="" width="20" height="20" />Lalia</a>
              <Show when={me.value()?.kind === "human"}>
                <a href="/inbox" aria-current={location.pathname === "/inbox" ? "page" : undefined} onClick={() => close()}>Inbox<Show when={mentions()}>{(count) => <Unread count={count()} kind="mention" />}</Show></a>
              </Show>
              <a href="/search" aria-current={location.pathname === "/search" ? "page" : undefined} onClick={() => close()}>Search</a>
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
    <Route path="/c/:name/:message?" component={ChannelPage} />
    <Route path="/boards" component={AllBoardsPage} />
    <Route path="/b/:id" component={BoardPage} />
    <Route path="/b/:id/analytics" component={AnalyticsPage} />
    <Route path="/analytics" component={AllBoardsAnalyticsPage} />
    <Route path="/tickets" component={TicketsPage} />
    <Route path="/t/:id/:comment?" component={TicketPage} />
    <Route path="/a/:name" component={PersonPage} />
    <Route path="/inbox" component={InboxPage} />
    <Route path="/d/:name" component={DirectPage} />
    {/* Old addresses, for links and bookmarks. */}
    <Route path={["/agents/:name", "/people/:name"]} component={() => <Navigate href={location.pathname.replace(/^\/(agents|people)/, "/a")} />} />
    <Route path="/search" component={SearchPage} />
    <Route path="*" component={() => <Navigate href="/" />} />
  </Router>
), document.getElementById("root")!);
