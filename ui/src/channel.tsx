import { useNavigate, useParams, useSearchParams } from "@solidjs/router";
import { createEffect, createSignal, For, on, onCleanup, Show } from "solid-js";
import { call, type Channel, type Delivery, type Message, type Page } from "./api";
import { NewTicket } from "./board";
import { live, onChange } from "./live";
import { ArchivedNote, attempt, Avatar, Composer, Dialog, Empty, Failure, Markdown, Menu, REDACT_WARNING, say, sayDelivery, Time, useSession } from "./shared";

const PAGE = 50;

export function ChannelPage() {
  const params = useParams<{ name: string }>();
  const [search, setSearch] = useSearchParams<{ m?: string }>();
  const navigate = useNavigate();
  const { me } = useSession();
  const channel = live(() => params.name, (name) => call<Channel>("channel.view", { channel: name }), (c) => c.type === "channels");
  const [messages, setMessages] = createSignal<Message[]>();
  const [earlier, setEarlier] = createSignal(false);
  const [later, setLater] = createSignal(false);
  const [replying, setReplying] = createSignal<Message>();
  const [editing, setEditing] = createSignal<Message>();
  const [ticketing, setTicketing] = createSignal<Message>();
  let scroller!: HTMLDivElement;

  const id = () => channel.value()?.id;
  const archived = () => channel.value()?.archived_at;
  const mayManage = () => !!channel.value() && (me().admin || channel.value()!.created_by === me().username);
  const note = () => (archived() ? { what: "channel", at: archived()!, restore: mayManage() ? () => put("restore") : undefined } : undefined);
  const put = (verb: "archive" | "restore") => attempt(async () => {
    await call(`channel.${verb}`, { channel: String(id()) });
    await channel.refresh();
  });
  const atEnd = () => scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight < 80;
  const toEnd = () => queueMicrotask(() => (scroller.scrollTop = scroller.scrollHeight));
  // A notice above or a growing draft below takes room; keep the newest message in sight.
  const room = new ResizeObserver(() => atEnd() && toEnd());
  onCleanup(() => room.disconnect());
  const list = (args: object) => call<Page<Message>>("message.list", { channel: String(id()), limit: PAGE, full: true, ...args });

  // Counts redactions, so that text fetched before one is never shown after it.
  let redactions = 0;
  const steady = async <T,>(fetch: () => Promise<T>): Promise<T> => {
    for (;;) {
      const before = redactions;
      const found = await fetch();
      if (before === redactions) return found;
    }
  };

  /** Fetch what is on screen again, quotes included, without moving anything. */
  const reload = () => steady(async () => {
    const [wanted, shown] = [id(), messages()];
    if (!wanted || !shown?.length) return;
    const fresh = new Map<number, Message>();
    for (let before = shown.at(-1)!.id + 1; before > shown[0]!.id;) {
      const page = await list({ before });
      for (const m of page.data) fresh.set(m.id, m);
      if (!page.next_cursor) break;
      before = page.data.at(-1)!.id;
    }
    return { wanted, fresh };
  }).then((found) => {
    if (!found || found.wanted !== id()) return;
    setMessages((all) => all?.map((m) => found.fresh.get(m.id) ?? m));
    // Forms that were filled with the text go too.
    for (const set of [setReplying, setEditing, setTicketing]) set((m) => (m && found.fresh.get(m.id)?.redacted_at ? undefined : m));
  }).catch(() => {});

  /** The newest messages, or the ones around a message somebody linked to. */
  const load = async (around?: number) => {
    const wanted = id();
    const page = await attempt(() => steady(async () => {
      const before = await list(around ? { before: around + 1 } : {});
      if (!around) return { data: before.data.reverse(), earlier: !!before.next_cursor, more: false };
      const after = await list({ after: around, order: "asc" });
      return { data: [...before.data.reverse(), ...after.data], earlier: !!before.next_cursor, more: !!after.next_cursor };
    }));
    if (!page || wanted !== id()) return;
    setMessages(page.data);
    setLater(page.more);
    setEarlier(page.earlier);
  };

  const jump = async (target: number) => {
    if (!messages()?.some((m) => m.id === target)) await load(target);
    const element = document.getElementById(`m${target}`);
    element?.scrollIntoView({ block: "center" });
    element?.classList.remove("flash");
    void element?.offsetWidth;
    element?.classList.add("flash");
  };

  createEffect(on(id, async (now) => {
    setMessages(undefined);
    setReplying(undefined);
    if (!now) return;
    if (search.m) return;
    await load();
    toEnd();
  }));
  createEffect(on(() => [id(), search.m] as const, async ([now, target]) => {
    if (!now || !target) return;
    await jump(Number(target));
  }));

  onChange(async (change) => {
    if (change.type === "redacted") {
      redactions++;
      return reload();
    }
    if (!id() || !messages()) return;
    if (change.type === "hello") {
      // Catch up after a lost connection without moving somebody who is reading back.
      if (!later() && atEnd()) await load().then(toEnd);
      else await reload();
      return;
    }
    if (change.type !== "message" || change.channel_id !== id()) return;
    const known = messages()!.some((m) => m.id === change.id);
    const out = !known && (later() || change.id! < (messages()!.at(-1)?.id ?? 0));
    if (out && !messages()!.some((m) => m.reply_to?.id === change.id)) return;
    const message = await steady(() => call<Message>("message.view", { id: change.id })).catch(() => undefined);
    if (!message || message.channel_id !== id()) return;
    const follow = !known && !out && (atEnd() || message.author === me().username);
    setMessages((all) => {
      const quoted = (m: Message) => m.reply_to?.id === message.id
        ? { ...m, reply_to: { ...m.reply_to, body: message.body.slice(0, 200), state: message.redacted_at ? "redacted" as const : message.deleted_at ? "deleted" as const : "available" as const } } : m;
      const rest = all!.filter((m) => m.id !== message.id).map(quoted);
      if (out) return rest;
      const at = rest.findIndex((m) => m.id > message.id);
      return at < 0 ? [...rest, message] : rest.toSpliced(at, 0, message);
    });
    if (follow) toEnd();
  });

  const loadEarlier = () => attempt(async () => {
    const height = scroller.scrollHeight - scroller.scrollTop;
    const page = await steady(() => list({ before: messages()![0]!.id }));
    setMessages((all) => [...page.data.reverse(), ...all!]);
    setEarlier(!!page.next_cursor);
    queueMicrotask(() => (scroller.scrollTop = scroller.scrollHeight - height));
  });

  const send = async (body: string) => {
    const reply = replying();
    const sent = await (reply ? call<Message & Delivery>("message.reply", { id: reply.id, body }) : call<Message & Delivery>("message.send", { channel: params.name, body }));
    setReplying(undefined);
    sayDelivery(sent);
    if (later()) {
      setSearch({ m: undefined });
      await load();
    }
    toEnd();
  };

  return (
    <Show when={!channel.error()} fallback={<Failure error={channel.error()!} what="channel" retry={channel.refresh} />}>
      <header class="bar">
        <h1><span class="mark">#</span>{channel.value()?.name ?? params.name}</h1>
        <p>{channel.value()?.topic}</p>
        <Show when={mayManage() && !archived()}>
          <Menu label="More actions"><button onClick={() => put("archive")}>Archive channel</button></Menu>
        </Show>
      </header>
      <div class="scroll" ref={(e) => { room.disconnect(); room.observe(scroller = e); }}>
        <Show when={earlier()}><button class="link more" onClick={loadEarlier}>Show earlier messages</button></Show>
        <Show when={messages()}>
          {(all) => (
            <ol class="messages">
              <For each={all()} fallback={<Empty title="Nothing here yet">{archived() ? "" : "Say something, or mention an agent to bring it in."}</Empty>}>
                {(m, i) => <Row message={m} previous={all()[i() - 1]} onJump={(target) => (search.m === String(target) ? void jump(target) : setSearch({ m: target }))}
                  onReply={() => setReplying({ ...m })} onEdit={() => setEditing(m)} onTicket={() => setTicketing(m)} fixed={!!archived()} />}
              </For>
            </ol>
          )}
        </Show>
        <Show when={later()}><button class="link more" onClick={async () => { setSearch({ m: undefined }); await load(); toEnd(); }}>Go to the newest messages</button></Show>
      </div>
      <Show when={note()}>{(n) => <ArchivedNote {...n()} />}</Show>
      {/* Hidden, not removed: a draft survives until the channel is restored. */}
      <div hidden={!!archived()}>
      <Composer label={replying() ? `Reply to ${replying()!.author}` : `Message #${params.name}`} button="Send" focus={replying()} also={replying() ? [replying()!.author] : []} onSend={send}>
        <Show when={replying()}>
          {(r) => <p class="replying"><span class="quote"><b>{r().author}</b> {plain(r().body)}</span><button type="button" class="icon" onClick={() => setReplying(undefined)} aria-label="Do not reply to this message">✕</button></p>}
        </Show>
      </Composer>
      </div>

      <Show when={editing()}>
        {(m) => (
          <Dialog title="Edit message" archived={note()} onClose={() => setEditing(undefined)}>
            <form class="stack" onSubmit={async (e) => {
              e.preventDefault();
              const body = String(new FormData(e.currentTarget).get("body"));
              const done = await attempt(() => call<Message & Delivery>("message.update", { id: m().id, body }));
              if (done) { sayDelivery(done); setEditing(undefined); }
            }}>
              <textarea name="body" rows="8" aria-label="Message" required>{m().body}</textarea>
              <p class="fine">Only people you newly mention are notified. Copies already in inboxes do not change.</p>
              <button class="primary">Save</button>
            </form>
          </Dialog>
        )}
      </Show>
      <Show when={ticketing()}>
        {(m) => (
          <NewTicket archived={note()} onClose={() => setTicketing(undefined)}
            title={plain(m().body).slice(0, 80)} description={`From ${m().author} in #${m().channel}:\n\n${m().body.replace(/^/gm, "> ").replace(/@(?=\w)/g, "@\u200b")}`}
            onCreated={async (t) => {
              const linked = await attempt(() => call("message.reply", { id: m().id, body: `Moved to #${t.id}. Let's continue there.` }));
              if (linked) say(`Created #${t.id} and linked it in the channel.`);
              navigate(`/t/${t.id}`);
            }} />
        )}
      </Show>
    </Show>
  );
}

const plain = (text: string) => text.replace(/[*_`#>\n]+/g, " ").replace(/ {2,}/g, " ").trim();

function Row(props: { message: Message; previous?: Message; onJump: (id: number) => void; onReply: () => void; onEdit: () => void; onTicket: () => void; fixed: boolean }) {
  const { me } = useSession();
  const m = () => props.message;
  const mine = () => m().author === me().username;
  const day = (message: Message) => new Date(message.created_at).toDateString();
  const newDay = () => !props.previous || day(props.previous) !== day(m());
  /** Follows on from the same author, so it needs no name of its own. */
  const joined = () => !newDay() && !m().reply_to && props.previous!.author === m().author && Date.parse(m().created_at) - Date.parse(props.previous!.created_at) < 5 * 60_000;

  return (
    <>
      <Show when={newDay()}><li class="day"><span>{new Date(m().created_at).toLocaleDateString([], { weekday: "long", day: "numeric", month: "long" })}</span></li></Show>
      <li class="message" classList={{ joined: joined() }} id={`m${m().id}`}>
        <Show when={!joined()}><Avatar name={m().author} /></Show>
        <div class="message-body">
          <Show when={!joined()}><p class="byline"><b>{m().author}</b> <Time at={m().created_at} /></p></Show>
          <Show when={m().reply_to}>
            {(q) => (
              <button class="quote" onClick={() => props.onJump(q().id)} title="Go to this message">
                <b>{q().author}</b> {q().state === "deleted" ? "This message was deleted" : plain(q().body)}
              </button>
            )}
          </Show>
          <Show when={!m().deleted_at} fallback={<p class="gone">This message was deleted.</p>}>
            <Markdown text={m().body} />
            <Show when={m().edited_at && !m().redacted_at}><small class="edited" title={new Date(m().edited_at!).toLocaleString()}>edited</small></Show>
          </Show>
        </div>
        <Show when={!m().deleted_at && (!props.fixed || me().admin)}>
          <div class="actions">
            <Show when={!props.fixed}><button onClick={props.onReply}>Reply</button></Show>
            <Menu label="More actions">
              <Show when={!props.fixed}>
                <button class="narrow" onClick={props.onReply}>Reply</button>
                <button onClick={props.onTicket}>Move to a ticket</button>
              </Show>
              <Show when={mine() && !m().redacted_at && !props.fixed}><button onClick={props.onEdit}>Edit</button></Show>
              <Show when={mine() && !props.fixed}><button onClick={() => confirm("Delete this message? Copies already in inboxes stay.") && attempt(() => call("message.delete", { id: m().id }))}>Delete</button></Show>
              <Show when={me().admin}><button class="danger" onClick={() => confirm(REDACT_WARNING) && attempt(() => call("admin.redact", { kind: "message", id: m().id }))}>Redact</button></Show>
            </Menu>
          </div>
        </Show>
      </li>
    </>
  );
}
