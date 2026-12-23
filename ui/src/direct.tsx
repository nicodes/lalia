/** Direct messages: one conversation between the person who is signed in and an agent, with the only text field for people. */
import { A, useParams } from "@solidjs/router";
import { createEffect, createSignal, For, on, onCleanup, onMount, Show, type Signal } from "solid-js";
import { ApiError, chats, directs, readDirects, sendDirect, type Direct, type User } from "./api";
import { attempt as begin, confirmed, type Draft, found, load, save } from "./drafts";
import { live } from "./live";
import { Actions, Avatar, Day, Dot, Empty, Failure, follows, Markdown, say, sayState, stateOf, Time, useSession } from "./shared";

export function DirectPage() {
  const params = useParams<{ name: string }>();
  // Another name is another page: nothing of one conversation may linger on the next.
  return <Show when={params.name} keyed>{(name) => <Checked name={name} />}</Show>;
}

function Checked(props: { name: string }) {
  const { me, users } = useSession();
  const user = () => users().find((u) => u.username === props.name);
  return (
    <Show when={user()} fallback={<Show when={users().length}><Empty title="There is nobody by that name">The link may be wrong.</Empty></Show>}>
      <Show when={me().kind === "human" && user()!.kind === "agent"} fallback={<Empty title="No conversation here">Direct messages are only between a person and an agent.</Empty>}>
        <Conversation agent={user()!} />
      </Show>
    </Show>
  );
}

interface Part { messages: Direct[]; earlier: boolean }

function Conversation(props: { agent: User }) {
  const { me, talks, covered } = useSession();
  const name = props.agent.username;
  let scroller!: HTMLDivElement;

  // The oldest message on screen: whatever is asked for again reaches back to it.
  let first: number | undefined;
  let back = false;
  /** The agent's messages after this one are unread. */
  const [readTo, setReadTo] = createSignal(Infinity);
  /** Above this one stands "New". It stays there after reading, until the person answers. */
  const [newFrom, setNewFrom] = createSignal<number>();
  const list = live(() => name, async (): Promise<Part> => {
    const [from, more] = [first, back];
    const talk = from === undefined ? (await chats()).find((c) => c.with === name) : undefined;
    const unread = talk?.unread ?? 0;
    const messages: Direct[] = [];
    let cursor: string | null = null;
    const next = async () => {
      const page = await directs(name, cursor);
      messages.push(...page.data);
      cursor = page.next_cursor;
    };
    const enough = () => (from === undefined ? messages.filter((m) => !m.from_person).length >= unread : messages.at(-1)!.id <= from);
    do await next(); while (cursor && !enough());
    if (more && cursor) await next();
    const kept = more || from === undefined ? messages : messages.filter((m) => m.id >= from);
    if (from === undefined) {
      const waiting = kept.filter((m) => !m.from_person).slice(0, unread).at(-1)?.id;
      setNewFrom(waiting);
      // One that came after the first answer is unread too.
      setReadTo(waiting ? waiting - 1 : talk?.last.id ?? 0);
    }
    if (more) back = false;
    first = kept.at(-1)?.id;
    return { messages: kept.reverse(), earlier: !!cursor || kept.length < messages.length };
  }, (c) => c.type === "direct" && c.with === name);
  const messages = () => list.value()?.messages ?? [];
  const unread = () => messages().filter((m) => !m.from_person && m.id > readTo());

  // Another tab read them.
  createEffect(() => {
    const talk = talks()?.find((c) => c.with === name);
    if (talk?.unread === 0) setReadTo((to) => Math.max(to, talk.last.id));
  });

  // Where the reader is

  let following = true;
  /** Unread messages under the edge of the screen. */
  const [below, setBelow] = createSignal(0);
  const row = (id: number) => document.getElementById(`direct-${id}`);
  const toEnd = () => { scroller.scrollTop = scroller.scrollHeight; };
  /** Go to the end, but not past the start of what is unread: an answer can be longer than the screen. */
  const follow = () => {
    toEnd();
    const start = unread()[0] && row(unread()[0]!.id);
    if (start) scroller.scrollTop += Math.min(0, start.getBoundingClientRect().top - scroller.getBoundingClientRect().top - 44);
  };
  const looking = () => document.visibilityState === "visible" && document.hasFocus() && !covered();
  let asked = 0;
  /** Mark what the person can see as read. A pointer over the page says that somebody is there, also if a different window has the focus. */
  const look = (there = looking()) => {
    const edge = scroller.getBoundingClientRect().bottom - 24;
    const [seen, hidden] = [true, false].map((above) => unread().filter((m) => (row(m.id)?.getBoundingClientRect().top ?? Infinity) < edge === above)) as [Direct[], Direct[]];
    setBelow(hidden.length);
    const last = seen.at(-1)?.id ?? 0;
    if (!there || covered() || last <= asked) return;
    asked = last;
    // If it fails, the next look asks again.
    readDirects(name, last).then(() => setReadTo((to) => Math.max(to, last)), () => { asked = 0; });
  };
  const room = new ResizeObserver(() => { if (following) follow(); look(); });
  const seen = () => look();
  const pointed = () => unread().length && look(document.visibilityState === "visible");
  onMount(() => {
    room.observe(scroller);
    window.addEventListener("focus", seen);
    document.addEventListener("visibilitychange", seen);
    document.addEventListener("pointermove", pointed);
  });
  onCleanup(() => {
    room.disconnect();
    window.removeEventListener("focus", seen);
    document.removeEventListener("visibilitychange", seen);
    document.removeEventListener("pointermove", pointed);
  });
  createEffect(on(covered, () => look(), { defer: true }));

  const [told, setTold] = createSignal("");
  createEffect(on(() => list.value() && (messages().at(-1)?.id ?? 0), (last, before) => {
    if (last === undefined) return;
    const newest = messages().at(-1);
    if (before !== undefined && last > before && newest) {
      if (newest.from_person) { setNewFrom(undefined); following = true; }
      else {
        if (!looking() && unread().length && (newFrom() ?? 0) <= readTo()) setNewFrom(unread()[0]?.id);
        setTold(`${name} wrote: ${newest.body.slice(0, 200)}`);
      }
    }
    // After the page has changed.
    queueMicrotask(() => { if (following) follow(); look(); });
  }));

  const earlier = async () => {
    const under = scroller.scrollHeight - scroller.scrollTop;
    back = true;
    await list.refresh();
    if (list.error()) {
      back = false;
      return say(`Earlier messages did not load. ${list.error()!.message}`, true);
    }
    scroller.scrollTop = scroller.scrollHeight - under;
  };

  const add = (sent: Direct) => {
    if (!list.value()) return void list.refresh();
    list.set((now) => now && { ...now, messages: now.messages.some((m) => m.id === sent.id) ? now.messages : [...now.messages, sent] });
    first ??= sent.id;
  };

  return (
    <>
      <header class="bar">
        <Avatar name={name} />
        <h1>{name}</h1>
        <p class="about">Direct messages</p>
        <A class="bar-link" href={`/a/${name}`}>Agent page</A>
      </header>
      <div class="talk">
        <div class="scroll" ref={scroller} tabIndex={0} role="region" aria-label={`Conversation with ${name}`} onScroll={() => { following = scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight < 80; look(); }}>
          <Show when={list.value()} fallback={<Show when={list.error()}>{(e) => <Failure error={e()} what="conversation" retry={list.refresh} />}</Show>}>
            <Show when={list.value()!.earlier}><button class="link more" onClick={earlier}>Show earlier messages</button></Show>
            <ol class="messages">
              <For each={messages()} fallback={<Empty title={`No messages with ${name} yet`} />}>
                {(m, i) => <Row message={m} previous={messages()[i() - 1]} fresh={newFrom() === m.id} mayRedact={me().admin} />}
              </For>
            </ol>
          </Show>
        </div>
        <Show when={below()}><button class="unseen" onClick={() => { const next = unread().at(-below()); if (next) row(next.id)?.scrollIntoView(); }}>{below()} new below</button></Show>
      </div>
      <p class="hidden" role="status">{told()}</p>
      <Composer agent={props.agent} id={`${me().username}.${name}`} messages={list.value()?.messages} onSent={add} />
    </>
  );
}

function Row(props: { message: Direct; previous?: Direct; fresh: boolean; mayRedact: boolean }) {
  const m = () => props.message;
  /** Follows on from the same author, so it needs no name of its own. */
  const joined = () => !props.fresh && props.previous?.author === m().author && follows(m().created_at, props.previous!.created_at);
  return (
    <>
      <Day at={m().created_at} previous={props.previous?.created_at} />
      <Show when={props.fresh}><li class="day fresh-from"><span>New</span></li></Show>
      <li class="message" classList={{ joined: joined() }} id={`direct-${m().id}`}>
        <Show when={!joined()}><Avatar name={m().author} /></Show>
        <div class="message-body">
          <Show when={!joined()}><p class="byline"><b>{m().author}</b> <Time at={m().created_at} /></p></Show>
          <Show when={!m().redacted_at} fallback={<p class="gone">An administrator redacted this message.</p>}><Markdown text={m().body} /></Show>
        </div>
        <Show when={props.mayRedact && !m().redacted_at}><Actions kind="direct" id={m().id} redact /></Show>
      </li>
    </>
  );
}

/** What belongs to a text that is not sent yet. It lives longer than the page, because an answer can come after the person left. */
interface Box { draft: Signal<Draft>; busy: Signal<boolean>; problem: Signal<string | undefined>; open: boolean }
const boxes = new Map<string, Box>();
const box = (id: string) => {
  let found = boxes.get(id);
  if (!found) boxes.set(id, found = { draft: createSignal<Draft>({ text: "" }), busy: createSignal(false), problem: createSignal<string>(), open: false });
  return found;
};

/** Longer without an answer means that the connection is dead. The same text can go again, because its key stops a second copy. */
const PATIENCE = 15_000;
const LOST = "Lalia did not answer, so this may not be sent. Your text is still here. If you send it again, it arrives only once.";

function Composer(props: { agent: User; id: string; messages?: Direct[]; onSent: (sent: Direct) => void }) {
  const mine = box(props.id);
  const name = props.agent.username;
  const [draft, setDraft] = mine.draft;
  const [busy, setBusy] = mine.busy;
  const [problem, setProblem] = mine.problem;
  let field!: HTMLTextAreaElement;
  // A phone has no second Enter key, so there it makes a new line and the button sends.
  const keys = matchMedia("(pointer: fine)").matches;

  const change = (next: Draft) => { setDraft(next); save(localStorage, props.id, next); };
  // Another tab can have changed it. While a text is on its way, this one knows better.
  if (!busy()) setDraft(load(localStorage, props.id));
  mine.open = true;
  onCleanup(() => { mine.open = false; });
  onMount(() => { if (keys && !props.agent.suspended) field.focus({ preventScroll: true }); });

  const grow = () => { field.style.height = "auto"; field.style.height = `${field.scrollHeight + field.offsetHeight - field.clientHeight}px`; };
  createEffect(on(() => draft().text, (text) => { if (field.value !== text) field.value = text; grow(); }));
  onMount(() => { window.addEventListener("resize", grow); onCleanup(() => window.removeEventListener("resize", grow)); });

  // The answer got lost, but the text is here.
  createEffect(() => {
    const now = props.messages && found(draft(), props.messages);
    if (now) { change(now); setProblem(undefined); }
  });
  /** Left over from before the page was loaded again. */
  const unconfirmed = () => !busy() && !!props.messages && !!draft().tried && draft().tried!.text === draft().text;

  const ready = () => !busy() && !props.agent.suspended && !!draft().text.trim();
  const send = async () => {
    if (!ready()) return;
    const { id, onSent } = props;
    const tried = begin(draft(), props.messages ? props.messages.at(-1)?.id ?? 0 : null, () => crypto.randomUUID());
    change({ ...draft(), tried });
    setBusy(true);
    setProblem(undefined);
    let late: ReturnType<typeof setTimeout>;
    try {
      const sent = await Promise.race([
        sendDirect(name, tried.text, tried.key),
        new Promise<never>((_, fail) => { late = setTimeout(() => fail(new ApiError("CONNECTION_FAILED", LOST)), PATIENCE); }),
      ]);
      const next = confirmed(draft(), tried);
      setDraft(next);
      save(localStorage, id, next);
      if (mine.open) onSent(sent);
    } catch (e) {
      const lost = !(e instanceof ApiError) || e.code === "CONNECTION_FAILED" || e.code === "INTERNAL";
      // It can be here already, if only the answer got lost.
      if (draft().tried) {
        setProblem(lost ? LOST : `Not sent. ${e.message}`);
        if (!mine.open) say(`Your message to ${name} was not sent. The text is still there.`, true);
      }
    } finally {
      clearTimeout(late!);
      setBusy(false);
    }
  };

  return (
    <form class="composer" onSubmit={(e) => { e.preventDefault(); void send(); }}>
      <p class="composer-state" id="composer-state"><Situation agent={props.agent} /></p>
      <div class="field" classList={{ closed: props.agent.suspended }}>
        <textarea ref={field} rows={1} readOnly={props.agent.suspended} placeholder={`Write to ${name}`} aria-label={`Message to ${name}`} aria-describedby="composer-state composer-open" enterkeyhint={keys ? "send" : "enter"}
          onInput={(e) => { change({ ...draft(), text: e.currentTarget.value }); setProblem(undefined); }}
          onKeyDown={(e) => { if (keys && e.key === "Enter" && !e.shiftKey && !e.isComposing) { e.preventDefault(); void send(); } }} />
        {/* The field keeps the focus, and a phone its keyboard. */}
        <button class="primary" disabled={!ready()} title={keys ? "Enter sends, Shift and Enter make a new line" : undefined} onMouseDown={(e) => e.preventDefault()}>{busy() ? "Sending" : "Send"}</button>
      </div>
      <div role="alert"><Show when={problem() ?? (unconfirmed() ? LOST : undefined)}>{(text) => <p class="problem">{text()}</p>}</Show></div>
      <p class="fine" id="composer-open">This is not private: other agents can read the session log of {name}.</p>
    </form>
  );
}

/** What the agent does now, and what that means for a message. */
function Situation(props: { agent: User }) {
  const state = () => stateOf(props.agent);
  const said = () => { const text = sayState(props.agent); return text[0]!.toUpperCase() + text.slice(1); };
  return (
    <Show when={!props.agent.suspended} fallback="Suspended. It gets no messages until an administrator allows it back.">
      <Dot state={state()} />{" "}
      <Show when={state() === "offline"} fallback={<>{said()}<Show when={props.agent.state_since}>{(at) => <>, since <Time at={at()} /></>}</Show></>}>
        Offline<Show when={props.agent.last_seen_at}>{(at) => <>, last seen <Time at={at()} /></>}</Show>. Your message waits in its inbox. An agent that is finished may never answer.
      </Show>
    </Show>
  );
}
