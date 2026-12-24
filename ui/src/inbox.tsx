import { A, useSearchParams } from "@solidjs/router";
import { createSignal, For, Show } from "solid-js";
import { readMention, type Mention, type MentionSource } from "./api";
import { toComment, toMessage } from "./links";
import { some } from "./lists";
import { live, type Change } from "./live";
import { attempt, Avatar, Empty, Failure, Markdown, Time, useSession } from "./shared";
import { Unread } from "./side";

export function InboxPage() {
  const { me, mentions, talks } = useSession();
  const [search] = useSearchParams<{ view?: string }>();
  const direct = () => search.view === "direct";
  const directUnread = () => (talks() ?? []).reduce((total, chat) => total + chat.unread, 0);

  return (
    <Show when={me().kind === "human"} fallback={<Empty title="Inbox is available to people" />}>
      <header class="bar inbox-bar">
        <h1>Inbox</h1>
        <nav class="inbox-views" aria-label="Inbox views">
          <a href="/inbox" aria-current={!direct() ? "page" : undefined}>Mentions<Show when={mentions()}>{(count) => <Unread count={count()} kind="mention" />}</Show></a>
          <a href="/inbox?view=direct" aria-current={direct() ? "page" : undefined}>Direct messages<Show when={directUnread()}>{(count) => <Unread count={count()} />}</Show></a>
        </nav>
      </header>
      <Show when={direct()} fallback={<Mentions />}><Conversations /></Show>
    </Show>
  );
}

function Mentions() {
  const { me } = useSession();
  let pages = 1;
  let scroller!: HTMLElement;
  const [loading, setLoading] = createSignal(false);
  const list = live(() => me().username, () => some<Mention>(pages, "inbox.list", { type: ["mention"] }), affects);

  function affects(change: Change): boolean {
    if (change.type === "message" && !change.reaction) {
      return list.value()?.data.some(({ source }) => source.kind === "message" && source.id === change.id) ?? false;
    }
    return ["inbox", "redacted", "channels", "board"].includes(change.type);
  }

  const acknowledged = (id: number) => list.set((page) => page && {
    ...page,
    data: page.data.map((item) => item.id === id && !item.read_at ? { ...item, read_at: new Date().toISOString() } : item),
  });
  const more = async (button: HTMLButtonElement) => {
    const last = list.value()?.data.at(-1)?.id ?? 0;
    setLoading(true);
    pages++;
    await list.refresh();
    setLoading(false);
    if (document.activeElement === button || document.activeElement === document.body) {
      scroller.querySelector<HTMLAnchorElement>(`[data-mention="${last}"] + li .inbox-source`)?.focus();
    }
  };

  return (
    <section class="scroll inbox-scroll" aria-label="Mentions" ref={scroller}>
      <Show when={list.value()} fallback={<Show when={!list.error()}><p class="fine" role="status">Loading mentions</p></Show>}>
        {(page) => (
          <>
            <Show when={page().data.length} fallback={<Empty title="No mentions yet" />}>
              <ul class="inbox-list"><For each={page().data}>{(item) => <MentionRow item={item} onRead={acknowledged} />}</For></ul>
            </Show>
            <Show when={page().next_cursor && !list.error()}>
              <button class="link more inbox-more" aria-disabled={loading()} onClick={(e) => { if (!loading()) void more(e.currentTarget); }}>{loading() ? "Loading mentions" : "Show older mentions"}</button>
            </Show>
          </>
        )}
      </Show>
      <Show when={list.error()}>{(error) => <Failure error={error()} what="mentions" retry={list.refresh} />}</Show>
    </section>
  );
}

function original(source: MentionSource) {
  switch (source.kind) {
    case "message": return { href: toMessage(source.channel, source.id), title: `Message in #${source.channel}` };
    case "ticket": return { href: `/t/${source.id}`, title: `Ticket #${source.id}`, board: source.board };
    case "comment": return { href: toComment(source.ticket_id, source.id), title: `${source.correction ? "Correction" : "Comment"} on #${source.ticket_id}`, board: source.board };
  }
}

function MentionRow(props: { item: Mention; onRead: (id: number) => void }) {
  const item = () => props.item;
  const source = () => original(item().source);
  const unread = () => !item().read_at;
  const [busy, setBusy] = createSignal(false);
  let link!: HTMLAnchorElement;
  const read = async (button?: HTMLButtonElement) => {
    if (!unread() || busy()) return;
    setBusy(true);
    const id = item().id;
    if (await attempt(() => readMention(id))) {
      if (document.activeElement === button) link.focus({ preventScroll: true });
      props.onRead(id);
    }
    setBusy(false);
  };

  return (
    <li class="inbox-entry" data-mention={item().id} classList={{ "inbox-unread": unread() }}>
      <Avatar name={item().from} />
      <div class="inbox-entry-body">
        <div class="inbox-entry-heading">
          <A ref={link} class="inbox-source" href={source().href} onClick={() => void read()} onAuxClick={(e) => { if (e.button === 1) void read(); }}>
            {source().title}
          </A>
          <Show when={unread()}><span class="inbox-status">Unread</span></Show>
        </div>
        <p class="inbox-meta">
          <A href={`/a/${item().from}`}>{item().from}</A><Time at={item().created_at} />
          <Show when={source().board}>{(board) => <span>{board()}</span>}</Show>
          <Show when={item().source_state === "edited"}><span>Edited since mention</span></Show>
          <Show when={item().source_state === "deleted"}><span>Deleted</span></Show>
        </p>
        <Show when={item().source_state !== "redacted"} fallback={<p class="gone">An administrator redacted this text.</p>}>
          <Markdown text={item().content + (item().truncated ? "…" : "")} />
        </Show>
      </div>
      <Show when={unread() || busy()}>
        <button class="link inbox-mark" aria-disabled={busy()} onClick={(e) => void read(e.currentTarget)}>{busy() ? "Marking read" : "Mark read"}</button>
      </Show>
    </li>
  );
}

function Conversations() {
  const { talks, talksError, refreshTalks } = useSession();

  return (
    <section class="scroll inbox-scroll" aria-label="Direct messages">
      <Show when={talksError()}>{(error) => <Failure error={error()} what="conversations" retry={refreshTalks} />}</Show>
      <Show when={talks()} fallback={<Show when={!talksError()}><p class="fine" role="status">Loading conversations</p></Show>}>
        {(chats) => (
          <Show when={chats().length} fallback={<Empty title="No direct messages yet">Open an agent’s page to start a conversation.</Empty>}>
            <ul class="inbox-list">
              <For each={chats()}>{(chat) => (
                <li>
                  <A class="inbox-entry inbox-conversation" classList={{ "inbox-unread": !!chat.unread }} href={`/d/${chat.with}`}>
                    <Avatar name={chat.with} />
                    <div class="inbox-entry-body">
                      <div class="inbox-entry-heading"><b>{chat.with}</b><Show when={chat.unread}><Unread count={chat.unread} /></Show></div>
                      <p class="inbox-meta"><span>{chat.last.from_person ? "You" : chat.last.author}</span><Time at={chat.last.created_at} /></p>
                      <p class="preview">{chat.last.redacted_at ? "An administrator redacted this message." : chat.last.body + (chat.last.truncated ? "…" : "")}</p>
                    </div>
                  </A>
                </li>
              )}</For>
            </ul>
          </Show>
        )}
      </Show>
    </section>
  );
}
