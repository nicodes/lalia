/** Pieces used on every page. */
import { createContext, createEffect, createSignal, For, onCleanup, Show, useContext, type Accessor, type JSX } from "solid-js";
import { ApiError, type Delivery, type User } from "./api";
import { mentions, render } from "./markdown";

export interface Session { me: Accessor<User>; users: Accessor<User[]>; names: Accessor<Set<string>>; unread: Accessor<number> }
export const SessionContext = createContext<Session>();
export const useSession = () => useContext(SessionContext)!;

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

export function sayDelivery(d: Delivery) {
  if (d.unresolved_mentions.length) say(`Posted, but nobody is called ${d.unresolved_mentions.map((n) => "@" + n).join(", ")}.`, true);
}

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

/** Online people first, each group by name. */
export const byPresence = (users: User[]) => users.toSorted((a, b) => Number(b.online) - Number(a.online) || a.username.localeCompare(b.username));

/** A filled green dot or a hollow grey ring, so that the shape says it too. */
export function Status(props: { user: User; hidden?: boolean }) {
  const text = () => props.user.online ? "online" : `offline${props.user.last_seen_at ? `, last seen ${new Date(props.user.last_seen_at).toLocaleString()}` : ""}`;
  return <i class="dot" classList={{ online: props.user.online }} role="img" aria-hidden={props.hidden} aria-label={props.user.online ? "online" : "offline"} title={`${props.user.username} is ${text()}`} />;
}

const hue = (name: string) => [...name].reduce((h, c) => (h * 31 + c.charCodeAt(0)) >>> 0, 7) % 8;

/** People are round and agents square, so you can tell who you are talking to. */
export function Avatar(props: { name: string; large?: boolean }) {
  const { users } = useSession();
  const user = () => users().find((u) => u.username === props.name);
  return (
    <span class={`avatar hue-${hue(props.name)}`} classList={{ human: user()?.kind === "human", large: props.large }}>
      <span aria-hidden="true">{props.name.replace(/[-_]/g, "").slice(0, 2)}</span>
      <Show when={user()}>{(u) => <Status user={u()} />}</Show>
    </span>
  );
}

export function Markdown(props: { text: string }) {
  const { names, me } = useSession();
  return <div class="prose" innerHTML={render(props.text, names(), me().username)} />;
}

// Time

const [now, setNow] = createSignal(Date.now());
setInterval(() => setNow(Date.now()), 30_000);

export function Time(props: { at: string }) {
  const text = () => {
    const date = new Date(props.at);
    const minutes = Math.floor((now() - date.getTime()) / 60_000);
    if (minutes < 1) return "just now";
    if (minutes < 60) return `${minutes} min ago`;
    if (date.toDateString() === new Date(now()).toDateString()) return date.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
    return date.toLocaleDateString([], { day: "numeric", month: "short" });
  };
  return <time dateTime={props.at} title={new Date(props.at).toLocaleString()}>{text()}</time>;
}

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

/** If what it is about gets archived meanwhile, it says so and keeps what was typed until that is undone. */
export function Dialog(props: { title: string; archived?: Archived; onClose: () => void; children: JSX.Element }) {
  let dialog!: HTMLDialogElement;
  let gone = false;
  createEffect(() => dialog.showModal());
  // Closing before it is removed gives the focus back to where it was.
  onCleanup(() => { gone = true; dialog.close(); });
  return (
    <dialog ref={dialog} onClose={() => gone || props.onClose()} onClick={(e) => e.target === dialog && dialog.close()} aria-label={props.title}>
      <div class="dialog-body">
        <header><h2>{props.title}</h2><button class="icon" onClick={() => dialog.close()} aria-label="Close">✕</button></header>
        <Show when={props.archived}>{(a) => <ArchivedNote {...a()} />}</Show>
        <fieldset disabled={!!props.archived}>{props.children}</fieldset>
      </div>
    </dialog>
  );
}

export interface Archived { what: string; at: string; restore?: () => unknown }

/** Says why something cannot be changed, and offers the way back to those who may take it. */
export const ArchivedNote = (props: Archived & { children?: JSX.Element }) => (
  <p class="notice archived-note">
    <span>This {props.what} was archived <Time at={props.at} />. You can read it, but not change it.</span>
    <Show when={props.restore}><button class="link" onClick={() => props.restore!()}>Restore it</button></Show>
    {props.children}
  </p>
);

// Writing

/** Says who a draft will reach, and whether they are online to see it now. */
function Reach(props: { draft: string; also: string[]; typing?: string }) {
  const { users, me } = useSession();
  const targets = () => [...new Set([...props.also, ...mentions(props.draft)])].filter((n) => n !== me().username && n !== props.typing);
  return (
    <Show when={targets().length} fallback={<span>Markdown works. @name notifies somebody, #42 links a ticket.</span>}>
      <span>Notifies</span>
      <For each={targets()}>
        {(name) => {
          const user = () => users().find((u) => u.username === name);
          return (
            <Show when={user()} fallback={<span class="reach unknown">@{name} does not exist</span>}>
              {(u) => <span class="reach"><Status user={u()} hidden />@{name}{u().online ? " online" : " offline, sees it later"}</span>}
            </Show>
          );
        }}
      </For>
    </Show>
  );
}

export function Composer(props: { label: string; button: string; also?: string[]; focus?: unknown; onSend: (body: string) => Promise<unknown>; children?: JSX.Element }) {
  const { users } = useSession();
  const [draft, setDraft] = createSignal("");
  const [busy, setBusy] = createSignal(false);
  const [query, setQuery] = createSignal<{ text: string; start: number }>();
  const [choice, setChoice] = createSignal(0);
  let area!: HTMLTextAreaElement;

  const matches = () => {
    const q = query();
    return q ? users().filter((u) => u.username.startsWith(q.text) && !u.suspended).slice(0, 6) : [];
  };
  const track = () => {
    setDraft(area.value);
    const before = area.value.slice(0, area.selectionStart);
    const at = /(?:^|[\s(])@([a-z0-9_-]*)$/i.exec(before);
    setQuery(at ? { text: at[1]!.toLowerCase(), start: before.length - at[1]!.length } : undefined);
    setChoice(0);
  };
  const pick = (user: User) => {
    const { start } = query()!;
    area.setRangeText(`${user.username} `, start, area.selectionStart, "end");
    track();
    area.focus();
  };
  const send = async () => {
    const body = draft().trim();
    if (!body || busy()) return;
    setBusy(true);
    const sent = await attempt(async () => (await props.onSend(draft()), true));
    setBusy(false);
    // A failed post keeps its text.
    if (sent) {
      area.value = "";
      track();
    }
    area.focus();
  };
  const keys = (e: KeyboardEvent) => {
    if (e.isComposing) return;
    const found = matches();
    if (found.length) {
      const step = { ArrowDown: 1, ArrowUp: -1 }[e.key];
      if (step) setChoice((c) => (c + step + found.length) % found.length);
      else if (e.key === "Enter" || e.key === "Tab") pick(found[choice()]!);
      else if (e.key === "Escape") setQuery(undefined);
      else return;
      e.preventDefault();
    } else if (e.key === "Enter" && !e.shiftKey) {
      e.preventDefault();
      void send();
    }
  };
  createEffect(() => props.focus && area.focus());

  return (
    <form class="composer" onSubmit={(e) => { e.preventDefault(); void send(); }}>
      <Show when={matches().length}>
        <ul class="suggestions" role="listbox" id="people" aria-label="People">
          <For each={matches()}>
            {(u, i) => (
              <li role="option" id={`person-${i()}`} aria-selected={i() === choice()} onMouseDown={(e) => { e.preventDefault(); pick(u); }}>
                <Avatar name={u.username} /> {u.username} <small aria-hidden="true">{u.online ? "online" : "offline"}</small>
              </li>
            )}
          </For>
        </ul>
      </Show>
      {props.children}
      <div class="composer-row">
        <textarea ref={area} rows="1" aria-label={props.label} placeholder={props.label} value={draft()} onInput={track} onClick={track} onKeyDown={keys} onBlur={() => setQuery(undefined)}
          aria-autocomplete="list" aria-controls="people" aria-activedescendant={matches().length ? `person-${choice()}` : undefined} />
        <button class="primary" disabled={busy() || !draft().trim()}>{props.button}</button>
      </div>
      <div class="hint"><Reach draft={draft()} also={props.also ?? []} typing={matches().length ? query()?.text : undefined} /></div>
    </form>
  );
}

/** A small menu of actions that closes when focus or the pointer leaves it. */
export function Menu(props: { label: string; children: JSX.Element }) {
  let details!: HTMLDetailsElement;
  const close = (e: Event) => details.open && !details.contains(e.target as Node) && (details.open = false);
  document.addEventListener("pointerdown", close);
  document.addEventListener("focusin", close);
  onCleanup(() => {
    document.removeEventListener("pointerdown", close);
    document.removeEventListener("focusin", close);
  });
  return (
    <details class="menu" ref={details} onKeyDown={(e) => e.key === "Escape" && (details.open = false)}>
      <summary aria-label={props.label} title={props.label}>⋯</summary>
      {/* First, so that a dialog opened from here gives the focus back to the menu. */}
      <div class="menu-items" on:click={{ capture: true, handleEvent: () => { details.querySelector("summary")!.focus(); details.open = false; } }}>{props.children}</div>
    </details>
  );
}

export const REDACT_WARNING = "Erase this text for good? It also disappears from every inbox and from search. The record stays and shows that it was redacted.";
