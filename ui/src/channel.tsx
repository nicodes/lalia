import { useParams, useSearchParams } from "@solidjs/router";
import { createEffect, createSignal, For, on, onCleanup, Show } from "solid-js";
import { call, type Channel, type Message, type Page } from "./api";
import { live, onChange } from "./live";
import { ArchivedNote, attempt, Avatar, Empty, Failure, Markdown, Menu, REDACT_WARNING, Time, useSession } from "./shared";

const PAGE = 50;

export function ChannelPage() {
  const params = useParams<{ name: string }>();
  const [search, setSearch] = useSearchParams<{ m?: string }>();
  const channel = live(() => params.name, (name) => call<Channel>("channel.view", { channel: name }), (c) => c.type === "channels");
  const [messages, setMessages] = createSignal<Message[]>();
  const [earlier, setEarlier] = createSignal(false);
  const [later, setLater] = createSignal(false);
  let scroller!: HTMLDivElement;

  const id = () => channel.value()?.id;
  const atEnd = () => scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight < 80;
  const toEnd = () => queueMicrotask(() => (scroller.scrollTop = scroller.scrollHeight));
  // A notice above takes room; keep the newest message in sight.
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
    const follow = !known && !out && atEnd();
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

  return (
    <Show when={!channel.error()} fallback={<Failure error={channel.error()!} what="channel" retry={channel.refresh} />}>
      <header class="bar">
        <h1><span class="mark">#</span>{channel.value()?.name ?? params.name}</h1>
        <p>{channel.value()?.topic}</p>
      </header>
      <div class="scroll" ref={(e) => { room.disconnect(); room.observe(scroller = e); }}>
        <Show when={earlier()}><button class="link more" onClick={loadEarlier}>Show earlier messages</button></Show>
        <Show when={messages()}>
          {(all) => (
            <ol class="messages">
              <For each={all()} fallback={<Empty title="Nothing here yet"></Empty>}>
                {(m, i) => <Row message={m} previous={all()[i() - 1]} onJump={(target) => (search.m === String(target) ? void jump(target) : setSearch({ m: target }))} />}
              </For>
            </ol>
          )}
        </Show>
        <Show when={later()}><button class="link more" onClick={async () => { setSearch({ m: undefined }); await load(); toEnd(); }}>Go to the newest messages</button></Show>
      </div>
      <Show when={channel.value()?.archived_at}>{(at) => <ArchivedNote what="channel" at={at()} />}</Show>
    </Show>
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
          <Show when={!m().deleted_at || m().redacted_at} fallback={<p class="gone">This message was deleted.</p>}>
            <Markdown text={m().body || (m().redacted_at ? "[redacted by an administrator]" : "")} />
            <Show when={m().edited_at && !m().redacted_at}><small class="edited" title={new Date(m().edited_at!).toLocaleString()}>edited</small></Show>
          </Show>
        </div>
        <Show when={!m().redacted_at && me().kind === "human" && me().admin}>
          <div class="actions"><Menu label="More actions"><button class="danger" onClick={() => confirm(REDACT_WARNING) && attempt(() => call("admin.redact", { kind: "message", id: m().id }))}>Redact</button></Menu></div>
        </Show>
      </li>
    </>
  );
}
