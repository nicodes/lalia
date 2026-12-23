import { expect, test } from "bun:test";
import type { Message } from "./api";
import { extend, follow, holds, join, type Range } from "./range";

const message = (id: number, body = `text ${id}`, quote?: number): Message => ({
  id, body, channel: "general", channel_id: 1, author: "engineer-2", created_at: "", edited_at: null, deleted_at: null, redacted_at: null,
  reply_to: quote ? { id: quote, author: "engineer-2", body: `text ${quote}`, truncated: false, state: "available" } : null,
});
const range = (ids: number[], more: Partial<Range> = {}): Range => ({ messages: ids.map((id) => message(id)), earlier: false, later: false, ...more });
const ids = (r: Range) => r.messages.map((m) => m.id);

test("an answer joins by ID and does not remove what came live", () => {
  // The page was read before 6 was written, and its answer came after it.
  const live = join(range([3, 4, 5]), [message(6)]);
  expect(ids(join(live, [message(4), message(5)]))).toEqual([3, 4, 5, 6]);
  expect(ids(join(range([3, 5]), [message(4), message(4)]))).toEqual([3, 4, 5]);
});

test("a message outside the part on screen stays out", () => {
  const linked = range([10, 11, 12], { earlier: true, later: true });
  expect(ids(join(linked, [message(90), message(2)]))).toEqual([10, 11, 12]);
  expect(holds(linked, 90)).toBe(false);
  expect(holds(range([10, 11, 12]), 90)).toBe(true);
  expect(ids(join(range([]), [message(1)]))).toEqual([1]);
});

test("a change also reaches the quotes, wherever the message is", () => {
  const quoting = { ...range([10], { later: true }), messages: [message(10, "yes", 2)] };
  const redacted = { ...message(2, "[redacted]"), redacted_at: "now" };
  expect(join(quoting, [redacted]).messages[0]!.reply_to).toMatchObject({ body: "[redacted]", state: "redacted" });
  expect(ids(join(quoting, [redacted]))).toEqual([10]);
});

test("earlier messages come once, also after two clicks", () => {
  const page = [message(1), message(2)];
  expect(ids(extend(extend(range([3, 4], { earlier: true }), page, false), page, false))).toEqual([1, 2, 3, 4]);
});

test("a long absence leaves no hidden gap", () => {
  // 90 came live after the connection was back, and 7 to 89 are not here yet.
  const back = join(range([4, 5]), [message(90)]);
  const next = follow(back, [message(6), message(7)], true);
  expect(ids(next)).toEqual([4, 5, 6, 7]);
  expect(next.later).toBe(true);
  expect(ids(follow(range([4, 5]), [message(6)], false))).toEqual([4, 5, 6]);
});
