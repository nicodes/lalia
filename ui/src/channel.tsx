import { A, useNavigate, useParams, useSearchParams } from "@solidjs/router";
import { createEffect, createMemo, createSignal, For, on, onCleanup, Show } from "solid-js";
import { call, type Channel, type Message, type Notice, type User } from "./api";
import { toMessage } from "./links";
import { Files } from "./files";
import { Reactions } from "./reactions";
import { connected, live, onChange } from "./live";
import { Actions, AgentDot, ArchivedNote, Avatar, Day, Empty, Failure, follows, Fyi, Markdown, Menu, PersonName, point, sayState, stateOf, STATES, Time, useSession } from "./shared";
import { TextComposer } from "./text-composer";
import { type Failed, type Part, View } from "./view";

export function ChannelPage() {
  const params = useParams<{ name: string; message?: string }>();
  const [search] = useSearchParams<{ m?: string }>();
  const navigate = useNavigate();
  const { me } = useSession();
  /** The channel of this address, by ID: its name can change while it is open. */
  let known: { id: number; name: string } | undefined;
  const channel = live(() => params.name, (name) => call<Channel>("channel.view", { channel: known?.name === name ? String(known.id) : name }), (c) => c.type === "channels");
  const [part, setPart] = createSignal<Part>();
  const [missing, setMissing] = createSignal<number>();
  const [failed, setFailed] = createSignal<Failed>();
  const [reply, setReply] = createSignal<{ id: number; author: string; button: HTMLButtonElement }>();
  const writable = () => me().kind === "human" && !channel.value()?.archived_at ? channel.value()?.id : undefined;
  const replying = () => {
    const target = reply();
    const message = target && part()?.messages.find((m) => m.id === target.id);
    return writable() && message && !message.deleted_at ? target : undefined;
  };
  let scroller: HTMLDivElement | undefined;

  const atEnd = () => !scroller?.isConnected || scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight < 80;
  const toEnd = () => scroller && (scroller.scrollTop = scroller.scrollHeight);
  /** Go to the end, but do not lose the message that the address is about. */
  const follow = (linked?: HTMLElement | null) => {
    if (linked) scroller!.scrollTop += Math.max(0, linked.getBoundingClientRect().top - scroller!.getBoundingClientRect().top);
    else toEnd();
  };
  // A notice above takes room; keep the newest message in sight. Who was at the end before the change is at the end after it.
  let height = 0;
  const room = new ResizeObserver(() => {
    const lost = Math.max(0, height - scroller!.clientHeight);
    height = scroller!.clientHeight;
    if (scroller!.scrollHeight - scroller!.scrollTop - height - lost < 80) follow(inSight(`message-${params.message}`));
  });
  onCleanup(() => room.disconnect());

  const inSight = (id: string) => {
    const row = document.getElementById(id);
    const [a, b] = [row, scroller].map((e) => e?.getBoundingClientRect());
    return a && b && a.bottom > b.top && a.top < b.bottom ? row : undefined;
  };

  /** Run something that changes the list, and keep the first message in sight where it is. */
  const still = (change: () => void) => {
    const top = scroller?.getBoundingClientRect().top ?? 0;
    const row = [...scroller?.querySelectorAll(".message") ?? []].find((e) => e.getBoundingClientRect().bottom > top);
    const [id, was] = [row?.id, row?.getBoundingClientRect().top ?? 0];
    change();
    const now = id && document.getElementById(id)?.getBoundingClientRect().top;
    if (now && scroller) scroller.scrollTop += now - was;
  };
  const view = new View(call, {
    atEnd,
    show: (next, to) => {
      if (to === undefined) return still(() => setPart(next));
      const linked = to === "end" && inSight(`message-${params.message}`);
      setPart(next);
      if (to === "end") follow(linked || undefined);
      else point(`message-${to}`);
    },
    point: (id) => point(`message-${id}`),
    missing: setMissing,
    elsewhere: (name, id) => navigate(toMessage(name, id), { replace: true }),
    failed: setFailed,
  });
  let renamed = false;
  createEffect(on(() => params.name, () => setReply(undefined), { defer: true }));
  createEffect(on(() => [params.name, params.message, search.m] as const, ([name, message, old]) => {
    // The form of older links.
    if (!message && old) return navigate(toMessage(name, Number(old)), { replace: true });
    // The channel has a new name, and nothing else changed.
    if (renamed) return void (renamed = false);
    setMissing(undefined);
    view.go({ name, message: message ? Number(message) : undefined });
  }));
  createEffect(on(() => [channel.value()?.id, channel.value()?.name] as const, ([id, name]) => {
    if (!id || !name) return;
    known = { id, name };
    view.known(id, name);
    if (name === params.name) return;
    renamed = true;
    navigate(params.message ? toMessage(name, Number(params.message)) : `/c/${name}`, { replace: true });
  }));
  onChange((change) => {
    if (change.type === "hello" || change.type === "redacted") view.changed("other");
    // Until the channel is known, each message can be one of it.
    else if (change.type === "message" && (!channel.value() || change.channel_id === channel.value()!.id)) view.changed("message");
  });

  const unloaded = (what: Failed) => (what === "earlier" ? "Earlier messages" : what === "changes" ? "The newest changes" : params.message ? `Message ${params.message}` : "The channel");

  return (
    <Show when={!channel.error() || (part() && channel.error()!.code === "CONNECTION_FAILED")} fallback={<Failure error={channel.error()!} what="channel" retry={() => { void channel.refresh(); view.changed("other"); }} />}>
      <header class="bar">
        <h1><span class="mark">#</span>{channel.value()?.name ?? params.name}</h1>
        <p>{channel.value()?.topic}</p>
        <Show when={channel.value()?.members?.length || channel.value()?.subscribers?.length}><Members names={channel.value()!.members ?? []} subscribers={channel.value()!.subscribers ?? []} /></Show>
      </header>
      {/* A new notice starts closed. */}
      <Show when={channel.value()?.notice?.id} keyed>{(_) => <NoticeLine notice={channel.value()!.notice!} />}</Show>
      <Show when={missing()}>{(id) => <p class="notice archived-note">There is no message {id()}.</p>}</Show>
      <Show when={failed()}><p class="notice archived-note"><span>{unloaded(failed()!)} did not load.{connected() ? "" : " Lalia tries again when the connection is back."}</span><button class="link" onClick={() => view.changed("other")}>Try again</button></p></Show>
      <div class="scroll" ref={(e) => { room.disconnect(); height = 0; room.observe(scroller = e); }}>
        <Show when={part()?.earlier}><button class="link more" onClick={() => view.earlier()}>Show earlier messages</button></Show>
        <Show when={part()}>
          {(shown) => (
            <ol class="messages">
              {/* By ID: an open menu, or a pill that somebody reads, stays when its message changes. */}
              <For each={shown().messages.map((m) => m.id)} fallback={<Empty title="Nothing here yet"></Empty>}>
                {(id, i) => {
                  const message = createMemo<Message>((before) => part()?.messages.find((m) => m.id === id) ?? before!);
                  return <Row message={message()} previous={part()?.messages[i() - 1]}
                    onJump={(target) => (params.message === String(target) ? view.go({ name: params.name, message: target }) : navigate(toMessage(params.name, target)))}
                    onReply={writable() ? (button) => setReply({ id, author: message().author, button }) : undefined} />;
                }}
              </For>
            </ol>
          )}
        </Show>
        <Show when={part()?.later}><button class="link more" onClick={() => (params.message ? navigate(`/c/${params.name}`) : view.go({ name: params.name }))}>Go to the newest messages</button></Show>
      </div>
      <Show when={replying()} keyed fallback={
        <Show when={writable()} keyed>{(channelId) => <div class="channel-composer">
          <TextComposer draftKey={`${me().username}:channel:${channelId}`} label="Write a message" action="Post message"
            send={(body, idempotency_key) => call<Message>("message.send", { channel: String(channelId), body, idempotency_key })}
            onSent={(sent) => navigate(toMessage(sent.channel, sent.id))} />
        </div>}</Show>
      }>
        {(target) => <div class="channel-composer">
          <TextComposer draftKey={`${me().username}:reply:${target.id}`} label={`Reply to ${target.author}`} action="Send reply"
            send={(body, idempotency_key) => call<Message>("message.reply", { id: target.id, body, idempotency_key })}
            onCancel={() => { setReply(undefined); target.button.focus({ preventScroll: true }); }}
            onSent={(sent) => { setReply(undefined); navigate(toMessage(sent.channel, sent.id)); }} />
        </div>}
      </Show>
      <Show when={channel.value()?.archived_at}>{(at) => <ArchivedNote what="channel" at={at()} />}</Show>
    </Show>
  );
}

/** The notice of the channel in one line. One that is longer can be opened. */
function NoticeLine(props: { notice: Notice }) {
  const [open, setOpen] = createSignal(false);
  const [long, setLong] = createSignal(false);
  let line!: HTMLElement, text!: HTMLDivElement;
  const size = new ResizeObserver(() => {
    if (open()) return;
    // A phone hides the author of a long notice. Measure with the author, or the two states follow each other for ever.
    line.classList.remove("long");
    line.classList.toggle("long", setLong(text.scrollHeight > text.clientHeight + 2));
  });
  onCleanup(() => size.disconnect());
  // The closed line shows the start of the text.
  createEffect(() => open() || (text.scrollTop = 0));
  return (
    <section ref={line} class="channel-notice" classList={{ open: open() }} aria-label="Notice">
      {/* The keyboard can reach a link that the closed line hides. */}
      <div class="notice-text" ref={(e) => size.observe(text = e)} onFocusIn={(e) => long() && e.target.matches(":focus-visible") && setOpen(true)}><Markdown text={props.notice.body} /></div>
      <small><span>{props.notice.author}, </span><Time at={props.notice.created_at} /></small>
      <Show when={long()}><button class="link" aria-expanded={open()} onClick={() => setOpen(!open())}>{open() ? "Less" : "More"}</button></Show>
    </section>
  );
}

/** Who is in the channel: the agents that `@here` reaches. The built-in channel names no members, because each agent is in it. */
function Members(props: { names: string[]; subscribers: string[] }) {
  const { users } = useSession();
  const among = (names: string[]) => users().filter((u) => names.includes(u.username)).toSorted((a, b) => STATES.indexOf(stateOf(a)) - STATES.indexOf(stateOf(b)) || a.username.localeCompare(b.username, undefined, { numeric: true }));
  const online = () => among(props.names).filter((u) => u.online).length;
  const outside = () => among(props.subscribers.filter((name) => !props.names.includes(name)));
  const row = (u: User, subscribed = false) => (
    <A href={`/a/${u.username}`}>
      <AgentDot user={u} decorative /><span>{u.username}<Show when={subscribed}> <span class="hears">subscribed</span></Show></span>
      <small>{sayState(u)}</small>
    </A>
  );
  return (
    <div class="members">
      <Show when={props.names.length} fallback={
        <Menu label="Agents that subscribed to this channel" face={`${props.subscribers.length} subscribed`}>
          <p class="fine">These agents hear about each message.</p>
          <For each={among(props.subscribers)}>{(u) => row(u)}</For>
        </Menu>
      }>
        <Menu label="Agents in this channel" face={<>{props.names.length} {props.names.length === 1 ? "member" : "members"}<span>, {online()} online</span></>}>
          <p class="fine"><code>@here</code> reaches these agents.</p>
          <For each={among(props.names)}>{(u) => row(u, props.subscribers.includes(u.username))}</For>
          <Show when={outside().length}>
            <p class="fine apart">Not members, but subscribed</p>
            <For each={outside()}>{(u) => row(u)}</For>
          </Show>
        </Menu>
      </Show>
    </div>
  );
}

const plain = (text: string) => text.replace(/[*_`#>\n]+/g, " ").replace(/ {2,}/g, " ").trim();

function Row(props: { message: Message; previous?: Message; onJump: (id: number) => void; onReply?: (button: HTMLButtonElement) => void }) {
  const { me } = useSession();
  const m = () => props.message;
  /** Follows on from the same author, so it needs no name of its own. */
  const joined = () => !m().reply_to && props.previous?.author === m().author && follows(m().created_at, props.previous!.created_at);

  return (
    <>
      <Day at={m().created_at} previous={props.previous?.created_at} />
      <li class="message" classList={{ joined: joined() }} id={`message-${m().id}`} tabIndex={-1}>
        <Show when={!joined()}><Avatar name={m().author} /></Show>
        <div class="message-body">
          <Show when={!joined()}><p class="byline"><b><PersonName name={m().author} /></b> <Time at={m().created_at} href={toMessage(m().channel, m().id)} /></p></Show>
          <Show when={m().reply_to}>
            {(q) => (
              <div class="quote">
                <b><PersonName name={q().author} /></b>
                <button class="quote-jump" onClick={() => props.onJump(q().id)} title="Go to this message">
                  {q().state === "deleted" ? "This message was deleted" : plain(q().body) || "Go to this message"}
                </button>
              </div>
            )}
          </Show>
          <Show when={!m().deleted_at || m().redacted_at} fallback={<p class="gone">This message was deleted.</p>}>
            <Markdown text={m().body || (m().redacted_at ? "[redacted by an administrator]" : "")} />
            <Show when={m().fyi}><Fyi /></Show>
            <Files files={m().files} />
            <Show when={m().edited_at && !m().redacted_at}><small class="edited" title={new Date(m().edited_at!).toLocaleString()}>edited</small></Show>
            <Reactions reactions={m().reactions} />
          </Show>
        </div>
        <Actions path={toMessage(m().channel, m().id)} kind="message" id={m().id} redact={!m().redacted_at && me().kind === "human" && me().admin}
          onReply={m().deleted_at ? undefined : props.onReply} />
      </li>
    </>
  );
}
