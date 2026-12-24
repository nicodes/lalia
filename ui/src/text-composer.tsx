import { createSignal, onCleanup, onMount, Show } from "solid-js";
import { ApiError } from "./api";
import { attempt, confirmed, load, save, type Draft } from "./drafts";

const LOST = "Lalia did not confirm the send. Your text is still here to try again.";

export function submitOnEnter(event: KeyboardEvent & { currentTarget: HTMLTextAreaElement }) {
  // Some input methods report key code 229 when they commit text with Enter.
  if (event.defaultPrevented || event.key !== "Enter" || event.shiftKey || event.isComposing || event.keyCode === 229) return;
  event.preventDefault();
  if (!event.repeat) event.currentTarget.form?.requestSubmit();
}

/** Keep a draft and its retry key until Lalia confirms the write. */
export function createPostDraft<T>(id: string, props: {
  send: (text: string, key: string) => Promise<T>;
  onSent: (sent: T) => void;
  valid?: (text: string) => boolean;
  lost?: string;
}) {
  const [draft, setDraft] = createSignal(load(localStorage, id));
  const [busy, setBusy] = createSignal(false);
  const [problem, setProblem] = createSignal("");
  const change = (next: Draft) => { setDraft(next); save(localStorage, id, next); };
  let present = true;
  onCleanup(() => { present = false; });
  const text = () => draft().text;
  const edit = (text: string) => { change({ ...draft(), text }); setProblem(""); };
  const ready = () => !busy() && (props.valid ? props.valid(text()) : !!text().trim());
  const lost = props.lost ?? LOST;

  const send = async () => {
    if (!ready()) return;
    const tried = attempt(draft(), null, () => crypto.randomUUID());
    change({ ...draft(), tried });
    setBusy(true);
    setProblem("");
    let timer: ReturnType<typeof setTimeout> | undefined;
    try {
      const sent = await Promise.race([
        props.send(tried.text, tried.key),
        new Promise<never>((_, fail) => {
          timer = setTimeout(() => fail(new ApiError("CONNECTION_FAILED", lost)), 15_000);
        }),
      ]);
      const kept = load(localStorage, id);
      if (kept.tried?.key === tried.key) save(localStorage, id, confirmed(kept, tried));
      if (present) {
        setDraft(confirmed(draft(), tried));
        props.onSent(sent);
      }
    } catch (e) {
      setProblem(e instanceof ApiError && e.code === "CONNECTION_FAILED" ? lost : e instanceof Error ? e.message : String(e));
    } finally {
      clearTimeout(timer);
      setBusy(false);
    }
  };
  return { text, edit, ready, send, busy, problem };
}

export function TextComposer<T>(props: {
  draftKey: string;
  label: string;
  action: string;
  send: (text: string, key: string) => Promise<T>;
  onSent: (sent: T) => void;
  onCancel?: () => void;
}) {
  const { text, edit, ready, send, busy, problem } = createPostDraft(props.draftKey, props);
  let field!: HTMLTextAreaElement;
  onMount(() => { if (props.onCancel) field.focus(); });

  return (
    <form class="text-composer" onSubmit={(e) => { e.preventDefault(); void send(); }}>
      <label>
        {props.label}
        <textarea ref={field} rows={3} value={text()} readOnly={busy()} enterkeyhint="send"
          onInput={(e) => edit(e.currentTarget.value)}
          onKeyDown={submitOnEnter} />
      </label>
      <Show when={problem()}>{(error) => <p class="problem" role="alert">{error()}</p>}</Show>
      <div class="text-composer-actions">
        <Show when={props.onCancel}><button type="button" disabled={busy()} onClick={props.onCancel}>Cancel</button></Show>
        <button class="primary" disabled={!ready()} title="Enter sends, Shift and Enter make a new line">{busy() ? "Sending" : props.action}</button>
      </div>
    </form>
  );
}
