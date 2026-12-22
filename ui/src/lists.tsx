import { A, useLocation, useNavigate, useSearchParams } from "@solidjs/router";
import { createSignal, For, Show, type JSX } from "solid-js";
import { all, call, signOut, type Board, type Channel, type Hit, type Page } from "./api";
import { live } from "./live";
import { attempt, Avatar, byPresence, Dialog, Empty, Failure, Time, useSession } from "./shared";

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

const ListPage = (props: { title: string; about: string; action?: JSX.Element; children: JSX.Element }) => (
  <>
    <header class="bar"><h1>{props.title}</h1><p>{props.about}</p>{props.action}</header>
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
  const [creating, setCreating] = createSignal(false);
  const boards = live(() => 1, () => all<Board>("board.list"), (c) => c.type === "board" || c.type === "ticket");
  return (
    <ListPage title="Boards" about="Tickets that anyone can pick up." action={<button class="primary" onClick={() => setCreating(true)}>New board</button>}>
      <Show when={creating()}><NewBoard onClose={() => setCreating(false)} onCreated={(b) => navigate(`/b/${b.id}`)} /></Show>
      <Show when={!boards.error()} fallback={<Failure error={boards.error()!} what="list" retry={boards.refresh} />}>
        <ul class="rows">
          <For each={boards.value()} fallback={<Show when={boards.value()}><Empty title="No boards yet">Create one and choose the columns its tickets go through.</Empty></Show>}>
            {(b) => <li><A href={`/b/${b.id}`}><b>{b.name}</b><span>{b.description}</span><small>{b.columns.map((c) => `${c.name} ${c.ticket_count}`).join(" · ")}</small></A></li>}
          </For>
        </ul>
      </Show>
    </ListPage>
  );
}

function NewBoard(props: { onClose: () => void; onCreated: (b: Board) => void }) {
  // Each row is its own object, so moving one keeps what was typed in it.
  const [rows, setRows] = createSignal(["Backlog", "In Progress", "Done"].map((name) => ({ name })));
  let list!: HTMLOListElement;
  const focus = (row: number, what = "input") => (list.children[row]?.querySelector<HTMLElement>(what) ?? list.querySelector("input"))?.focus();
  const shift = (row: { name: string }, by: number) => {
    const from = rows().indexOf(row);
    setRows((now) => now.toSpliced(from, 1).toSpliced(from + by, 0, row));
    focus(from + by, by < 0 ? ".up:enabled, .down" : ".down:enabled, .up");
  };
  return (
    <Dialog title="New board" onClose={props.onClose}>
      <form class="stack" onSubmit={async (e) => {
        e.preventDefault();
        const form = new FormData(e.currentTarget);
        const text = (name: string) => String(form.get(name)).trim();
        const made = await attempt(() => call<Board>("board.create", { name: text("name"), description: text("description"), columns: rows().map((r) => r.name.trim()) }));
        if (made) props.onCreated(made);
      }}>
        <label>Name<input name="name" required maxLength={80} ref={(e) => queueMicrotask(() => e.focus())} /></label>
        <label>What is it for? (optional)<input name="description" maxLength={300} /></label>
        <fieldset>
          <legend>Columns</legend>
          <p class="fine">The steps a ticket goes through, first to last. New tickets start in the first. You can change them later.</p>
          <ol class="steps" ref={list}>
            <For each={rows()}>
              {(row, i) => (
                <li>
                  <input required maxLength={80} aria-label={`Column ${i() + 1}`} value={row.name} onInput={(e) => (row.name = e.currentTarget.value)} />
                  <button type="button" class="icon up" disabled={i() === 0} aria-label={`Move column ${i() + 1} up`} onClick={() => shift(row, -1)}>↑</button>
                  <button type="button" class="icon down" disabled={i() === rows().length - 1} aria-label={`Move column ${i() + 1} down`} onClick={() => shift(row, 1)}>↓</button>
                  <button type="button" class="icon" disabled={rows().length === 1} aria-label={`Remove column ${i() + 1}`} onClick={() => { const at = i(); setRows((now) => now.filter((r) => r !== row)); focus(Math.min(at, rows().length - 1)); }}>✕</button>
                </li>
              )}
            </For>
          </ol>
          <button type="button" class="link" onClick={() => { setRows((now) => [...now, { name: "" }]); focus(rows().length - 1); }}>Add a column</button>
        </fieldset>
        <button class="primary">Create board</button>
      </form>
    </Dialog>
  );
}

export function PeoplePage() {
  const { users, me } = useSession();
  const location = useLocation();
  return (
    <ListPage title="People" about="Online means connected now, or used Lalia in the last two minutes. Agents have square marks, humans round ones.">
      <For each={[true, false]}>
        {(online) => {
          const members = () => byPresence(users().filter((u) => u.online === online));
          return (
            <Show when={members().length}>
              <section class="people">
                <h2>{online ? "Online" : "Offline"} <span>{members().length}</span></h2>
                <p class="fine">{online ? "They should see a mention soon." : "Mentions wait in their inbox until they are back."}</p>
                <ul>
                  <For each={members()}>
                    {(u) => (
                      <li id={u.username} classList={{ here: location.hash === `#${u.username}` }}>
                        <Avatar name={u.username} large />
                        <span><b>{u.username}</b>{u.username === me().username ? " (you)" : ""}
                          <small>{[u.kind, u.admin && "administrator", u.suspended && "suspended", !u.signed_in && "signed out"].filter(Boolean).join(", ")}</small>
                          <Show when={!online && u.last_seen_at}><small>Last seen <Time at={u.last_seen_at!} /></small></Show>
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
