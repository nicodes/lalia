/** The messages on screen: a part of the channel without gaps. Answers join it by message ID, in whatever order they arrive. */
import type { Message } from "./api";

export interface Range { messages: Message[]; /** There are more before or after it. */ earlier: boolean; later: boolean }

const byId = (a: Message, b: Message) => a.id - b.id;
const last = (range: Range) => range.messages.at(-1)?.id ?? 0;

/** Whether a message belongs in the part on screen. */
export const holds = (range: Range, id: number) => range.messages.some((m) => m.id === id) || (id > (range.messages[0]?.id ?? 0) && (!range.later || id < last(range)));
export const quotes = (range: Range, id: number) => range.messages.some((m) => m.reply_to?.id === id);

/** Put in the newest text of these messages, also where others quote them. Those outside the part on screen stay out. */
export function join(range: Range, found: Message[]): Range {
  if (!found.length) return range;
  const fresh = new Map(found.map((m) => [m.id, m]));
  const quoted = (m: Message) => {
    const q = m.reply_to && fresh.get(m.reply_to.id);
    return q ? { ...m, reply_to: { ...m.reply_to!, body: q.body.slice(0, 200), state: q.redacted_at ? "redacted" as const : q.deleted_at ? "deleted" as const : "available" as const } } : m;
  };
  const kept = range.messages.filter((m) => !fresh.has(m.id));
  return { ...range, messages: [...kept, ...[...fresh.values()].filter((m) => holds(range, m.id))].map(quoted).sort(byId) };
}

/** Add the page before the part on screen. */
export function extend(range: Range, page: Message[], more: boolean): Range {
  const known = new Set(range.messages.map((m) => m.id));
  return { ...range, messages: [...page.filter((m) => !known.has(m.id)), ...range.messages].sort(byId), earlier: more };
}

/** Add the page after it. If there are more still, what came live lies behind a gap, so the range ends at the page. */
export function follow(range: Range, page: Message[], more: boolean): Range {
  const next = join(range, page);
  const end = page.at(-1)?.id;
  return more && end ? { ...next, messages: next.messages.filter((m) => m.id <= end), later: true } : next;
}
