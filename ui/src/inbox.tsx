import { A, useNavigate, useParams } from "@solidjs/router";
import { createSignal, For, Show } from "solid-js";
import { call, type Notification, type Page, type Reason } from "./api";
import { live } from "./live";
import { attempt, Avatar, Empty, Failure, Markdown, Time, useSession } from "./shared";

const REASON: Record<Reason, string> = { mention: "mentioned you", reply: "replied to you", assignment: "assigned a ticket", comment: "commented on your ticket", archive: "archived a ticket you hold" };
const why = (n: Notification) => n.reasons.map((r) => REASON[r]).join(" and ");
const where = (n: Notification) => (n.source.channel ? `#${n.source.channel}` : `ticket #${n.source.ticket_id ?? n.source.id}`);
const link = (n: Notification) => (n.source.kind === "message" ? `/c/${n.source.channel}?m=${n.source.id}` : `/t/${n.source.ticket_id ?? n.source.id}`);

export function InboxPage() {
  const params = useParams<{ id?: string }>();
  const navigate = useNavigate();
  const { unread } = useSession();
  const [filter, setFilter] = createSignal<"unread" | "all">("unread");
  const [type, setType] = createSignal<Reason | "">("");
  const [query, setQuery] = createSignal("");
  const [pages, setPages] = createSignal(1);
  const changed = (c: { type: string }) => ["notification", "inbox", "redacted"].includes(c.type);

  const list = live(() => ({ filter: filter(), type: type(), query: query().trim(), pages: pages() }), async (k) => {
    const args = { limit: 50, ...(k.filter === "unread" && { unread: true }), ...(k.type && { type: k.type }), ...(k.query && { query: k.query }) };
    let page: Page<Notification> = { data: [], next_cursor: null };
    for (let i = 0; i < k.pages && (i === 0 || page.next_cursor); i++) {
      const next: Page<Notification> = await call(k.query ? "inbox.search" : "inbox.list", { ...args, cursor: page.next_cursor });
      page = { data: [...page.data, ...next.data], next_cursor: next.next_cursor };
    }
    return page;
  }, changed);
  const open = live(() => (params.id ? Number(params.id) : undefined), (id) => call<Notification>("inbox.view", { id }), changed);
  const mark = (n: Notification) => attempt(() => call(n.read_at ? "inbox.unread" : "inbox.read", { id: n.id }));
  const only = (f: "unread" | "all") => { setFilter(f); setPages(1); };

  return (
    <>
      <header class="bar">
        <h1>Inbox</h1>
        <div class="switch" role="group" aria-label="Show">
          <button aria-pressed={filter() === "unread"} onClick={() => only("unread")}>Unread</button>
          <button aria-pressed={filter() === "all"} onClick={() => only("all")}>Everything</button>
        </div>
        <span class="spacer" />
        <button disabled={!unread() || !!query() || !!type()} onClick={() => attempt(() => call("inbox.read-all", { up_to: list.value()?.data[0]?.id }))}>Mark all read</button>
      </header>
      <div class="inbox" classList={{ reading: !!params.id }}>
        <section class="inbox-list" aria-label="Notifications">
          <form class="filters" onSubmit={(e) => { e.preventDefault(); setQuery(String(new FormData(e.currentTarget).get("q"))); setPages(1); }}>
            <input type="search" name="q" placeholder="Search your inbox" aria-label="Search your inbox" onInput={(e) => !e.currentTarget.value && setQuery("")} />
            <select aria-label="Type" onChange={(e) => { setType(e.currentTarget.value as Reason | ""); setPages(1); }}>
              <option value="">All types</option><option value="mention">Mentions</option><option value="reply">Replies</option><option value="assignment">Assignments</option><option value="comment">Comments</option><option value="archive">Archived</option>
            </select>
          </form>
          <Show when={!list.error()} fallback={<Failure error={list.error()!} what="inbox" retry={list.refresh} />}>
            <Show when={list.value()}>
              {(page) => (
                <ul>
                  <For each={page().data} fallback={
                    query() || type() ? <Empty title="Nothing matches" /> : filter() === "unread" ? <Empty title="You are up to date">New mentions, replies, assignments and comments on your tickets appear here.</Empty> : <Empty title="No notifications yet" />
                  }>
                    {(n) => (
                      <li classList={{ unread: !n.read_at, here: params.id === String(n.id) }}>
                        <A href={`/inbox/${n.id}`}>
                          <Avatar name={n.from} />
                          <span><span class="byline"><b>{n.from}</b> {why(n)}</span><span class="preview">{n.content}</span><span class="byline">{where(n)} · <Time at={n.created_at} /></span></span>
                        </A>
                      </li>
                    )}
                  </For>
                  <Show when={page().next_cursor}><li><button class="link more" onClick={() => setPages((p) => p + 1)}>Show older</button></li></Show>
                </ul>
              )}
            </Show>
          </Show>
          <p class="fine">Notifications are kept for good, as they were when they were sent.</p>
        </section>
        <section class="inbox-item" aria-label="Notification">
          <Show when={params.id} fallback={<Empty title="Choose a notification" />}>
            <button class="link back" onClick={() => navigate("/inbox")}>Inbox</button>
            <Show when={!open.error()} fallback={<Failure error={open.error()!} what="notification" retry={open.refresh} />}>
              <Show when={open.value()}>
                {(n) => (
                  <article>
                    <header><Avatar name={n().from} large /><div><h2>{n().from} {why(n())}</h2><p class="byline">{where(n())} · {new Date(n().created_at).toLocaleString()}</p></div></header>
                    <Show when={n().source_state !== "available"}>
                      <p class="notice">{{ edited: "The original was edited later. This is what it said when it reached you.", deleted: "The original was deleted. This is your copy.", redacted: "An administrator erased the text.", available: "" }[n().source_state]}</p>
                    </Show>
                    <div class="snapshot"><Markdown text={n().content} /></div>
                    <div class="row">
                      <A class="button primary" href={link(n())}>{n().source.kind === "message" ? "Open in channel" : "Open ticket"}</A>
                      <button onClick={() => mark(n())}>{n().read_at ? "Mark as unread" : "Mark as read"}</button>
                    </div>
                  </article>
                )}
              </Show>
            </Show>
          </Show>
        </section>
      </div>
    </>
  );
}
