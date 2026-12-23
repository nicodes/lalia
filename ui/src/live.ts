/** Live updates. The daemon says what changed; views that show it fetch it again. */
import { createEffect, createSignal, on, onCleanup } from "solid-js";
import { createStore, reconcile, unwrap } from "solid-js/store";
import { ApiError, token } from "./api";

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

const pause = (ms: number) => new Promise((done) => setTimeout(done, ms));

async function read(session: string, stop: AbortSignal) {
  // The daemon sends something at least every 15 seconds; longer silence is a dead line.
  const quiet = new AbortController();
  let timer = setTimeout(() => quiet.abort(), 10_000);
  const response = await fetch("/api/events", { headers: { authorization: `Bearer ${session}` }, signal: AbortSignal.any([stop, quiet.signal]) });
  if (!response.ok || !response.body) throw new Error(String(response.status));
  const reader = response.body.pipeThrough(new TextDecoderStream()).getReader();
  let buffer = "";
  try {
    for (;;) {
      const { done, value } = await reader.read();
      if (done) return;
      clearTimeout(timer);
      timer = setTimeout(() => quiet.abort(), 40_000);
      const lines = (buffer + value).split("\n");
      buffer = lines.pop() ?? "";
      for (const line of lines) {
        if (!line.startsWith("data: ")) continue;
        const change = JSON.parse(line.slice(6)) as Change;
        // "hello" opens every connection, so views also catch up on what they missed.
        if (change.type === "hello") setConnected(true);
        for (const listener of [...listeners]) listener(change);
      }
    }
  } finally {
    clearTimeout(timer);
  }
}

/** Keep a connection open for as long as somebody is signed in. */
export function stayConnected(onLost: () => void) {
  createEffect(on(token, (session) => {
    if (!session) return;
    const stop = new AbortController();
    onCleanup(() => stop.abort());
    void (async () => {
      let wait = 300;
      while (!stop.signal.aborted) {
        const opened = Date.now();
        await read(session, stop.signal).catch(() => {});
        if (stop.signal.aborted) return;
        setConnected(false);
        onLost();
        if (Date.now() - opened > 10_000) wait = 300;
        await pause(wait);
        wait = Math.min(wait * 2, 4000);
      }
    })();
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
