/**
 * What a person began to write to an agent. The browser keeps the text until Lalia has it, so that
 * neither a lost connection nor a different page can lose it, and nothing arrives twice.
 */
import type { Direct } from "./api";

/** A text that was sent, before Lalia confirmed it. */
export interface Attempt { text: string; key: string; /** The last message that was there before. Null if the conversation was not loaded yet. */ after: number | null }
export interface Draft { text: string; tried?: Attempt }

const PLACE = "lalia.draft.";

export function load(store: Pick<Storage, "getItem">, id: string): Draft {
  try {
    const kept = JSON.parse(store.getItem(PLACE + id) ?? "null") as Draft | null;
    return typeof kept?.text === "string" ? kept : { text: "" };
  } catch {
    return { text: "" };
  }
}

export function save(store: Pick<Storage, "setItem" | "removeItem">, id: string, draft: Draft) {
  if (draft.text || draft.tried) store.setItem(PLACE + id, JSON.stringify(draft));
  else store.removeItem(PLACE + id);
}

/** Send this text. The same text again is the same attempt, so its key stops a second copy. */
export const attempt = (draft: Draft, after: number | null, key: () => string): Attempt =>
  draft.tried?.text === draft.text ? draft.tried : { text: draft.text, key: key(), after };

/** Lalia confirmed it. What the person wrote behind it meanwhile stays. */
export const confirmed = (draft: Draft, sent: Attempt): Draft => ({
  text: draft.text.startsWith(sent.text) ? draft.text.slice(sent.text.length).replace(/^\n+/, "") : draft.text,
  ...(draft.tried && draft.tried.key !== sent.key && { tried: draft.tried }),
});

/** The answer got lost, but the text is in the conversation. An edited text stays, because it says something else. */
export function found(draft: Draft, messages: Pick<Direct, "id" | "from_person" | "body" | "question_answer">[]): Draft | undefined {
  const tried = draft.tried;
  if (tried && tried.after !== null && messages.some((m) => m.from_person && !m.question_answer && m.id > tried.after! && m.body === tried.text)) return { text: draft.text === tried.text ? "" : draft.text };
}
