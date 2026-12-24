/** Pieces used on every page. */
import { A } from "@solidjs/router";
import { createContext, createEffect, createSignal, For, onCleanup, Show, useContext, type Accessor, type JSX } from "solid-js";
import { ApiError, call, type AgentState, type Chat, type TicketStatus, type User } from "./api";
import { render } from "./markdown";

export interface Session {
  me: Accessor<User>; users: Accessor<User[]>; names: Accessor<Set<string>>;
  mentions: Accessor<number>;
  /** The conversations of a person with agents. */
  talks: Accessor<Chat[] | undefined>;
  talksError: Accessor<ApiError | undefined>;
  refreshTalks: () => void;
  /** The menu of a phone lies over the page, so nobody sees what is on it. */
  covered: Accessor<boolean>;
}
export const SessionContext = createContext<Session>();
export const useSession = () => useContext(SessionContext)!;

export const TicketStatusLabel = (props: { status: TicketStatus }) => <span class="ticket-status" classList={{ closed: props.status === "closed" }}>{props.status === "closed" ? "Closed" : "Open"}</span>;

// Toasts

const [toast, setToast] = createSignal<{ text: string; bad: boolean }>();
let hideToast: ReturnType<typeof setTimeout>;

export function say(text: string, bad = false) {
  clearTimeout(hideToast);
  setToast({ text, bad });
  hideToast = setTimeout(() => setToast(undefined), bad ? 8000 : 4500);
}

/** Do something for the user and tell them if it did not work. */
export async function attempt<T>(work: () => Promise<T>): Promise<T | undefined> {
  try {
    return await work();
  } catch (e) {
    say(e instanceof ApiError ? e.message : String(e), true);
  }
}

export const Toast = () => (
  <div class="toast-area" role="status" aria-live="polite">
    <Show when={toast()}>{(t) => <button class="toast" classList={{ bad: t().bad }} onClick={() => setToast(undefined)} title="Dismiss">{t().text}</button>}</Show>
  </div>
);

/** A new passcode, on screen this once. */
export function Passcode(props: { value: string; children?: JSX.Element }) {
  const [copied, setCopied] = createSignal(false);
  return (
    <>
      <output class="passcode">{props.value}</output>
      <div class="row">
        <button type="button" onClick={() => attempt(async () => { await navigator.clipboard.writeText(props.value); setCopied(true); })}>{copied() ? "Copied" : "Copy passcode"}</button>
        {props.children}
      </div>
    </>
  );
}

// People

export const STATES: AgentState[] = ["working", "waiting", "idle", "offline"];
export const stateOf = (u: User): AgentState => u.state ?? (u.online ? "idle" : "offline");
/** The state in words, with what a waiting agent waits for. */
export const sayState = (u: User) => `${stateOf(u)}${stateOf(u) === "waiting" && u.waiting_for ? ` for ${u.waiting_for}` : ""}${u.state_is_guess ? " (a guess)" : ""}`;

/** The colour of a state. Idle is a ring and offline is smaller, so that the shape says it too. */
export const Dot = (props: { state: AgentState }) => <i class={`dot ${props.state}`} aria-hidden="true" />;
export const AgentDot = (props: { user: User }) => <i class={`dot ${stateOf(props.user)}`} role="img" aria-label={stateOf(props.user)} title={`${props.user.username} is ${sayState(props.user)}`} />;

/** The public harness and model, with the same fallbacks wherever an agent is named. */
export function agentDetails(user: User | undefined): string[] {
  if (user?.kind !== "agent") return [];
  const { harness, model } = user;
  if (!harness) return model ? [model] : [];
  return model && model !== "unknown" ? [harness, `(${model})`] : [harness];
}

export function PersonName(props: { name: string; avatar?: boolean }) {
  const { users } = useSession();
  const details = () => agentDetails(users().find((u) => u.username === props.name)).join(" ");
  return (
    <A class="person-name" classList={{ person: props.avatar }} href={`/a/${props.name}`}>
      <Show when={props.avatar}><Avatar name={props.name} /></Show>
      <span>{props.name}<Show when={details()}>{(text) => <>{" "}<small class="agent-details">{text()}</small></>}</Show></span>
    </A>
  );
}

const hue = (name: string) => [...name].reduce((h, c) => (h * 31 + c.charCodeAt(0)) >>> 0, 7) % 8;

/** People are round and agents square, so you can tell who you are talking to. */
export function Avatar(props: { name: string; large?: boolean }) {
  const { users } = useSession();
  const user = () => users().find((u) => u.username === props.name);
  return (
    <span class={`avatar hue-${hue(props.name)}`} classList={{ human: user()?.kind === "human", large: props.large }}>
      <span aria-hidden="true">{props.name.replace(/[-_]/g, "").slice(0, 2)}</span>
      <Show when={user()?.kind === "agent" && user()}>{(u) => <AgentDot user={u()} />}</Show>
    </span>
  );
}

export function Markdown(props: { text: string }) {
  const { names, me } = useSession();
  return <div class="prose" innerHTML={render(props.text, names(), me().username)} />;
}

// Time

export const [now, setNow] = createSignal(Date.now());
setInterval(() => setNow(Date.now()), 30_000);

/** When it was. With `href` it is also the permanent link to the thing. */
export function Time(props: { at: string; href?: string }) {
  const text = () => {
    const date = new Date(props.at);
    const minutes = Math.floor((now() - date.getTime()) / 60_000);
    if (minutes < 1) return "just now";
    if (minutes < 60) return `${minutes} min ago`;
    if (date.toDateString() === new Date(now()).toDateString()) return date.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
    return date.toLocaleDateString([], { day: "numeric", month: "short" });
  };
  const time = <time dateTime={props.at} title={new Date(props.at).toLocaleString()}>{text()}</time>;
  return <Show when={props.href} fallback={time}>{(href) => <A class="when" href={href()}>{time}</A>}</Show>;
}

const day = (at: string) => new Date(at).toDateString();
/** Whether something came so soon after the one before that it needs no byline of its own. */
export const follows = (at: string, previous: string) => day(at) === day(previous) && Date.parse(at) - Date.parse(previous) < 5 * 60_000;

/** The line above the first message of a day. */
export const Day = (props: { at: string; previous?: string }) => (
  <Show when={!props.previous || day(props.previous) !== day(props.at)}><li class="day"><span>{new Date(props.at).toLocaleDateString([], { weekday: "long", day: "numeric", month: "long" })}</span></li></Show>
);

// Layout

export const Empty = (props: { title: string; children?: JSX.Element }) => (
  <div class="empty"><h2>{props.title}</h2><Show when={props.children}><p>{props.children}</p></Show></div>
);

/** What to show instead of a page that could not load. */
export function Failure(props: { error: ApiError; what: string; retry: () => void }) {
  const denied = () => props.error.code === "FORBIDDEN";
  const missing = () => props.error.code === "NOT_FOUND";
  return (
    <Empty title={denied() ? `You do not have access to this ${props.what}` : missing() ? `There is no such ${props.what}` : `This ${props.what} did not load`}>
      {denied() ? "Ask an administrator if you should have it." : missing() ? "The link may be wrong." : props.error.message}{" "}
      <Show when={!denied() && !missing()}><button class="link" onClick={props.retry}>Try again</button></Show>
    </Empty>
  );
}

export function Dialog(props: { title: string; picture?: boolean; onClose: () => void; children: JSX.Element }) {
  let dialog!: HTMLDialogElement;
  let gone = false;
  createEffect(() => dialog.showModal());
  // Closing before it is removed gives the focus back to where it was.
  onCleanup(() => { gone = true; dialog.close(); });
  return (
    <dialog ref={dialog} classList={{ "for-picture": props.picture }} onClose={() => gone || props.onClose()} onClick={(e) => e.target === dialog && dialog.close()} aria-label={props.title}>
      <div class="dialog-body">
        <header><h2>{props.title}</h2><button class="icon" onClick={() => dialog.close()} aria-label="Close">✕</button></header>
        {props.children}
      </div>
    </dialog>
  );
}

export const ArchivedNote = (props: { what: string; at: string; children?: JSX.Element }) => (
  <p class="notice archived-note"><span>This {props.what} was archived <Time at={props.at} />.</span>{props.children}</p>
);

/** A small menu of actions that closes when focus or the pointer leaves it. */
export function Menu(props: { label: string; face?: JSX.Element; children: JSX.Element }) {
  let details!: HTMLDetailsElement;
  const [up, setUp] = createSignal(false);
  /** Upward if there is no room below on the screen, but above. */
  const place = () => {
    setUp(false);
    if (!details.open) return;
    const [button, items] = [details.querySelector("summary")!, details.querySelector(".menu-items")!].map((e) => e.getBoundingClientRect()) as [DOMRect, DOMRect];
    const room = details.closest(".scroll")?.getBoundingClientRect() ?? { top: 0, bottom: innerHeight };
    setUp(items.bottom > room.bottom && button.top - items.height > room.top);
  };
  const close = (e: Event) => details.open && !details.contains(e.target as Node) && (details.open = false);
  document.addEventListener("pointerdown", close);
  document.addEventListener("focusin", close);
  onCleanup(() => {
    document.removeEventListener("pointerdown", close);
    document.removeEventListener("focusin", close);
  });
  return (
    <details class="menu" classList={{ up: up() }} ref={details} onToggle={place} onKeyDown={(e) => e.key === "Escape" && (details.open = false)}>
      <summary aria-label={props.label} title={props.label}>{props.face ?? "⋯"}</summary>
      {/* First, so that a dialog opened from here gives the focus back to the menu. */}
      <div class="menu-items" on:click={{ capture: true, handleEvent: () => { details.querySelector("summary")!.focus(); details.open = false; } }}>{props.children}</div>
    </details>
  );
}

const copy = (path: string) => attempt(async () => {
  await navigator.clipboard.writeText(location.origin + path);
  say("Link copied");
});

/** Copies the full address of `path`. */
export const CopyLink = (props: { path: string }) => (
  <button class="copy-link" aria-label="Copy link" title="Copy link" onClick={() => copy(props.path)}>
    <svg class="glyph" viewBox="0 0 16 16" aria-hidden="true"><path d="M6.8 9.2a2.6 2.6 0 0 0 3.7 0l2.3-2.3a2.6 2.6 0 0 0-3.7-3.7l-.9.9M9.2 6.8a2.6 2.6 0 0 0-3.7 0L3.2 9.1a2.6 2.6 0 0 0 3.7 3.7l.9-.9" /></svg>
  </button>
);

/** The sign of a text that was sent with `--fyi`. */
export const Fyi = () => <small class="fyi" title="Sent with --fyi: it does not wake an agent, and comes with the next item that does">for information</small>;

/** What one can do with a message or a comment. On a phone, all of it is in the menu. A direct message has no address of its own. */
export const Actions = (props: { path?: string; kind: "message" | "comment" | "direct"; id: number; redact: boolean; onReply?: (button: HTMLButtonElement) => void }) => (
  <div class="actions" classList={{ "only-copy": !props.redact }}>
    <Show when={props.onReply}><button class="reply-action" onClick={(e) => props.onReply!(e.currentTarget)}>Reply</button></Show>
    <Show when={props.path}>{(path) => <CopyLink path={path()} />}</Show>
    <Menu label="More actions">
      <Show when={props.path}>{(path) => <button class="phone-only" onClick={() => copy(path())}>Copy link</button>}</Show>
      <Show when={props.redact}><button class="danger" onClick={() => confirm(REDACT_WARNING) && attempt(() => call("admin.redact", { kind: props.kind, id: props.id }))}>Redact</button></Show>
    </Menu>
  </div>
);

/** Bring an item into view, give it the keyboard focus and mark it for a moment. */
export function point(id: string, block: ScrollLogicalPosition = "center") {
  const element = document.getElementById(id);
  element?.scrollIntoView({ block });
  element?.focus({ preventScroll: true });
  element?.classList.remove("flash");
  void element?.offsetWidth;
  element?.classList.add("flash");
}

export const REDACT_WARNING = "Erase this text for good? It also disappears from every inbox and from search. The record stays and shows that it was redacted.";

const FEW = 5;
/** The first links of a list, and a button for the others. */
export function Few(props: { all: string[]; children: (one: string) => JSX.Element }) {
  const [open, setOpen] = createSignal(false);
  // To hide only one would save no room.
  const shown = () => (open() || props.all.length <= FEW + 1 ? props.all : props.all.slice(0, FEW));
  /** The button goes away, so the first link that it opened gets the focus. */
  const unfold = (e: MouseEvent & { currentTarget: HTMLElement }) => {
    const list = e.currentTarget.parentElement!;
    setOpen(true);
    list.querySelectorAll("a")[FEW]?.focus();
  };
  return (
    <>
      <For each={shown()}>{props.children}</For>
      <Show when={shown().length < props.all.length}><button class="link" onClick={unfold}>and {props.all.length - shown().length} more</button></Show>
    </>
  );
}
