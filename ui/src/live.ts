/** Live updates. The daemon says what changed; views that show it fetch it again. */
import { createEffect, createSignal, on, onCleanup } from "solid-js";
import { createStore, reconcile, unwrap } from "solid-js/store";
import { ApiError, currentSession, token } from "./api";

export interface Change { type: string; id?: number; channel_id?: number; board_id?: number; reaction?: boolean; username?: string; /** For `direct`: the agent of the conversation that has something new, or that this person read or redacted. */ with?: string }
type Listener = (change: Change) => void;

const listeners = new Set<Listener>();
const [connected, setConnected] = createSignal(true);
export { connected };

/** Call `listener` for each change while the current component lives. */
export function onChange(listener: Listener) {
  listeners.add(listener);
  onCleanup(() => listeners.delete(listener));
}

const pause = (ms: number, stop: AbortSignal) => new Promise<void>((resolve) => {
  const done = () => { clearTimeout(timer); stop.removeEventListener("abort", done); resolve(); };
  const timer = setTimeout(done, ms);
  if (stop.aborted) done();
  else stop.addEventListener("abort", done, { once: true });
});

async function read(session: string, stop: AbortSignal, emit: Listener) {
  // The daemon sends something at least every 15 seconds; longer silence is a dead line.
  const quiet = new AbortController();
  let timer = setTimeout(() => quiet.abort(), 10_000);
  try {
    const response = await fetch("/api/events", { headers: { authorization: `Bearer ${session}` }, signal: AbortSignal.any([stop, quiet.signal]) });
    if (!response.ok || !response.body) throw new Error(String(response.status));
    const reader = response.body.pipeThrough(new TextDecoderStream()).getReader();
    let buffer = "";
    for (;;) {
      const { done, value } = await reader.read();
      if (done) return;
      clearTimeout(timer);
      timer = setTimeout(() => quiet.abort(), 40_000);
      const lines = (buffer + value).split("\n");
      buffer = lines.pop() ?? "";
      for (const line of lines) {
        if (!line.startsWith("data: ")) continue;
        emit(JSON.parse(line.slice(6)) as Change);
      }
    }
  } finally {
    clearTimeout(timer);
    quiet.abort();
  }
}

async function connect(session: string, stop: AbortSignal, emit: Listener, lost: () => void) {
  let wait = 300;
  while (!stop.aborted && currentSession(session)) {
    const opened = Date.now();
    await read(session, stop, emit).catch(() => {});
    if (stop.aborted || !currentSession(session)) return;
    lost();
    if (Date.now() - opened > 10_000) wait = 300;
    await pause(wait, stop);
    wait = Math.min(wait * 2, 4000);
  }
}

type Relay = { kind: "join"; tab: string }
  | { kind: "change"; change: Change; to?: string }
  | { kind: "lost"; to?: string };

/** One exclusive lock holds the stream. Tabs waiting for it receive the same changes. */
async function share(session: string, stop: AbortSignal, emit: Listener, lost: () => void) {
  const digest = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(session));
  const name = `lalia.events.${Array.from(new Uint8Array(digest), (byte) => byte.toString(16).padStart(2, "0")).join("")}`;
  const current = () => !stop.aborted && currentSession(session);
  if (!current()) return;
  const tab = crypto.randomUUID();
  const relay = new BroadcastChannel(name);
  const send = (message: Relay) => { if (current()) relay.postMessage(message); };
  let owner = false;
  let hello: Change | undefined;
  let disconnected = false;
  relay.onmessage = ({ data }: MessageEvent<Relay>) => {
    if (!current() || !data) return;
    if (data.kind === "join") {
      if (owner && hello) send({ kind: "change", change: hello, to: data.tab });
      else if (owner && disconnected) send({ kind: "lost", to: data.tab });
      return;
    }
    if (owner || (data.to && data.to !== tab)) return;
    if (data.kind === "change" && typeof data.change?.type === "string") emit(data.change);
    else if (data.kind === "lost") lost();
  };
  try {
    send({ kind: "join", tab });
    await navigator.locks.request(name, { signal: stop }, async () => {
      owner = true;
      await connect(session, stop, (change) => {
        if (!current()) return;
        if (change.type === "hello") { hello = change; disconnected = false; }
        send({ kind: "change", change });
        emit(change);
      }, () => {
        hello = undefined;
        if (!disconnected) send({ kind: "lost" });
        disconnected = true;
        lost();
      });
    });
  } finally {
    relay.close();
  }
}

/** Keep signed-in tabs up to date, including when a page is restored from the browser cache. */
export function stayConnected(onLost: () => void) {
  createEffect(on(token, (session) => {
    setConnected(true);
    if (!session) return;
    let page: AbortController | undefined;
    const leave = () => page?.abort();
    const enter = () => {
      if (page && !page.signal.aborted) return;
      const stop = (page = new AbortController()).signal;
      const current = () => !stop.aborted && currentSession(session);
      const emit = (change: Change) => {
        if (!current()) return;
        // "hello" opens every connection, so views also catch up on what they missed.
        if (change.type === "hello") setConnected(true);
        for (const listener of [...listeners]) listener(change);
      };
      const lost = () => {
        if (!current()) return;
        setConnected(false);
        onLost();
      };
      const direct = () => connect(session, stop, emit, lost);
      if (navigator.locks && typeof BroadcastChannel === "function" && crypto.subtle) {
        void share(session, stop, emit, lost).catch(() => current() ? direct() : undefined);
      } else void direct();
    };
    window.addEventListener("pagehide", leave);
    window.addEventListener("pageshow", enter);
    onCleanup(() => {
      leave();
      window.removeEventListener("pagehide", leave);
      window.removeEventListener("pageshow", enter);
    });
    enter();
  }));
}

/**
 * Load something and keep it fresh: again whenever `key` changes, and whenever a change
 * passes `affects`. The old value stays on screen meanwhile, and only the parts that differ
 * are drawn again, so focus and scrolling survive.
 */
export function live<K, T>(key: () => K | undefined, load: (key: K) => Promise<T>, affects: (change: Change) => boolean) {
  const [store, setStore] = createStore<{ value?: T }>({});
  const value = () => store.value;
  const setValue = (next: (now: T | undefined) => T | undefined) => setStore("value" as never, reconcile(next(unwrap(store).value), { key: "id" }) as never);
  const [error, setError] = createSignal<ApiError>();
  let turn = 0;
  const refresh = async () => {
    const k = key();
    if (k === undefined) return;
    const mine = ++turn;
    try {
      const loaded = await load(k);
      if (mine === turn) {
        setValue(() => loaded);
        setError(undefined);
      }
    } catch (e) {
      if (mine === turn) setError(e as ApiError);
    }
  };
  createEffect(on(key, () => {
    setValue(() => undefined);
    setError(undefined);
    void refresh();
  }));
  onChange((change) => (change.type === "hello" || affects(change)) && void refresh());
  return { value, error, refresh, set: setValue };
}
