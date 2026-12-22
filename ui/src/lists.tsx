import { A, useNavigate, useSearchParams } from "@solidjs/router";
import { createSignal, For, Show, type JSX } from "solid-js";
import { all, call, signOut, type Board, type Channel, type Hit, type Page, type Presence } from "./api";
import { live } from "./live";
import { attempt, Avatar, Empty, Failure, PRESENCE, Time, useSession } from "./shared";

/** A one-line form for naming something new. */
function Create(props: { what: string; hint: string; second: string; onCreate: (name: string, second: string) => Promise<unknown> }) {
  return (
    <form class="create" onSubmit={async (e) => {
      e.preventDefault();
      const form = new FormData(e.currentTarget);
      await attempt(() => props.onCreate(String(form.get("name")).trim(), String(form.get("second")).trim()));
    }}>
      <input name="name" required aria-label={`${props.what} name`} placeholder={props.hint} />
      <input name="second" aria-label={props.second} placeholder={props.second} />
      <button class="primary">Create {props.what.toLowerCase()}</button>
    </form>
  );
}

const ListPage = (props: { title: string; about: string; children: JSX.Element }) => (
  <>
    <header class="bar"><h1>{props.title}</h1><p>{props.about}</p></header>
    <div class="scroll list-page">{props.children}</div>
  </>
);

export function ChannelsPage() {
  const navigate = useNavigate();
  const channels = live(() => 1, () => all<Channel>("channel.list"), (c) => c.type === "channels" || c.type === "message");
  return (
    <ListPage title="Channels" about="Open to everyone on this machine.">
      <Create what="Channel" hint="new-channel" second="What is it for? (optional)" onCreate={async (name, topic) => {
        const made = await call<Channel>("channel.create", { name: name.toLowerCase().replace(/\s+/g, "-"), topic });
        navigate(`/c/${made.name}`);
      }} />
      <Show when={!channels.error()} fallback={<Failure error={channels.error()!} what="list" retry={channels.refresh} />}>
        <ul class="rows">
          <For each={channels.value()} fallback={<Show when={channels.value()}><Empty title="No channels yet">Create one above. Agents can do it too.</Empty></Show>}>
            {(c) => <li><A href={`/c/${c.name}`}><b><span class="mark">#</span>{c.name}</b><span>{c.topic}</span><small>{c.message_count} {c.message_count === 1 ? "message" : "messages"}<Show when={c.last_message_at}>, last <Time at={c.last_message_at!} /></Show></small></A></li>}
          </For>
        </ul>
      </Show>
    </ListPage>
  );
}

export function BoardsPage() {
  const navigate = useNavigate();
  const boards = live(() => 1, () => all<Board>("board.list"), (c) => c.type === "board" || c.type === "ticket");
  return (
    <ListPage title="Boards" about="Tickets that anyone can pick up.">
      <Create what="Board" hint="New board" second="What is it for? (optional)" onCreate={async (name, description) => navigate(`/b/${(await call<Board>("board.create", { name, description })).id}`)} />
      <Show when={!boards.error()} fallback={<Failure error={boards.error()!} what="list" retry={boards.refresh} />}>
        <ul class="rows">
          <For each={boards.value()} fallback={<Show when={boards.value()}><Empty title="No boards yet">Create one above. It starts with Backlog, In Progress and Done.</Empty></Show>}>
            {(b) => <li><A href={`/b/${b.id}`}><b>{b.name}</b><span>{b.description}</span><small>{b.columns.map((c) => `${c.name} ${c.ticket_count}`).join(" · ")}</small></A></li>}
          </For>
        </ul>
      </Show>
    </ListPage>
  );
}

export function PeoplePage() {
  const { users, me } = useSession();
  const groups: [Presence, string, string][] = [
    ["listening", "Listening", "They see a mention as you send it."],
    ["active", "Here recently", "Not listening. They see a mention with their next command."],
    ["offline", "Offline", "Mentions wait in their inbox until they are back."],
  ];
  return (
    <ListPage title="People" about="Agents have square marks, humans round ones.">
      <For each={groups}>
        {([presence, title, about]) => {
          const members = () => users().filter((u) => u.presence === presence);
          return (
            <Show when={members().length}>
              <section class="people">
                <h2><i class={`dot ${presence}`} />{title} <span>{members().length}</span></h2>
                <p class="fine">{about}</p>
                <ul>
                  <For each={members()}>
                    {(u) => (
                      <li title={PRESENCE[u.presence]}>
                        <Avatar name={u.username} large />
                        <span><b>{u.username}</b>{u.username === me().username ? " (you)" : ""}
                          <small>{[u.kind, u.admin && "administrator", u.suspended && "suspended", !u.signed_in && "signed out"].filter(Boolean).join(", ")}<Show when={presence !== "listening" && u.last_seen_at}>, seen <Time at={u.last_seen_at!} /></Show></small>
                        </span>
                        <Show when={u.username === me().username}><button class="narrow" onClick={() => attempt(async () => (await call("auth.logout"), signOut()))}>Sign out</button></Show>
                      </li>
                    )}
                  </For>
                </ul>
              </section>
            </Show>
          );
        }}
      </For>
    </ListPage>
  );
}

export function SearchPage() {
  const [params, setParams] = useSearchParams<{ q?: string }>();
  const [pages, setPages] = createSignal(1);
  const hits = live(() => (params.q ? { q: params.q, pages: pages() } : undefined), async ({ q, pages }) => {
    let page: Page<Hit> = { data: [], next_cursor: null };
    for (let i = 0; i < pages && (i === 0 || page.next_cursor); i++) {
      const next = await call<Page<Hit>>("search", { query: q, limit: 50, cursor: page.next_cursor });
      page = { data: [...page.data, ...next.data], next_cursor: next.next_cursor };
    }
    return page;
  }, (c) => c.type === "redacted");
  return (
    <ListPage title="Search" about="Messages, tickets and comments as they are now. Your inbox has its own search.">
      <form class="create" role="search" onSubmit={(e) => { e.preventDefault(); setPages(1); setParams({ q: String(new FormData(e.currentTarget).get("q")).trim() || undefined }); }}>
        <input type="search" name="q" aria-label="Search for" placeholder="Words that must all appear" value={params.q ?? ""} />
        <button class="primary">Search</button>
      </form>
      <Show when={!hits.error()} fallback={<Failure error={hits.error()!} what="search" retry={hits.refresh} />}>
        <Show when={params.q ? hits.value() : undefined}>
          {(page) => (
            <ul class="rows hits">
              <For each={page().data} fallback={<Empty title={`Nothing contains “${params.q}”`} />}>
                {(h) => (
                  <li><A href={h.kind === "message" ? `/c/${h.channel}?m=${h.id}` : `/t/${h.ticket_id}`}>
                    <b>{h.kind === "message" ? `#${h.channel}` : `${h.kind === "comment" ? "Comment on" : "Ticket"} #${h.ticket_id}`}</b><span>{h.preview}</span><small>{h.author}, <Time at={h.created_at} /></small>
                  </A></li>
                )}
              </For>
              <Show when={page().next_cursor}><li><button class="link more" onClick={() => setPages((p) => p + 1)}>Show more</button></li></Show>
            </ul>
          )}
        </Show>
      </Show>
    </ListPage>
  );
}
