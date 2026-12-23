import { beforeEach, expect, test } from "bun:test";
import type { Message } from "./api";
import { type Part, View } from "./view";

/** A daemon with invented messages. A test can hold its answers back, and cut the connection. */
class Daemon {
  all: Message[] = [];
  cut = false;
  calls: string[] = [];
  /** The names of the channels, by ID. */
  names = ["", "one", "two"];
  held: { op: string; args: Record<string, number>; release: () => void }[] = [];
  hold: (op: string, args: Record<string, number>) => boolean = () => false;

  post(count: number, channel = "one") {
    for (let i = 0; i < count; i++) this.all.push({ id: this.all.length + 1, channel, channel_id: this.names.indexOf(channel), body: `text ${this.all.length + 1}` } as Message);
  }
  redact(id: number) {
    this.all = this.all.map((m) => (m.id === id ? { ...m, body: "", redacted_at: "now" } : m));
  }
  ask = async <T,>(op: string, args: object) => {
    const a = args as Record<string, number> & { channel: string; order?: string };
    this.calls.push(op);
    const lost = () => { if (this.cut) throw { code: "CONNECTION_FAILED" }; };
    lost();
    // The answer says what was true when it was asked, however late it comes.
    const answer = this.answer(op, a);
    if (this.hold(op, a)) await new Promise<void>((release) => this.held.push({ op, args: a, release }));
    await Promise.resolve();
    lost();
    if (answer === undefined) throw { code: "NOT_FOUND" };
    return structuredClone(answer) as T;
  };
  private answer(op: string, a: Record<string, number> & { channel: string; order?: string }) {
    if (op === "message.view") return this.all.find((m) => m.id === a.id);
    const id = Number(a.channel) || this.names.indexOf(a.channel);
    if (id < 1) return undefined;
    const found = this.all.filter((m) => m.channel_id === id && m.id < (a.before ?? Infinity) && m.id > (a.after ?? 0));
    if (a.order !== "asc") found.reverse();
    return { data: found.slice(0, a.limit), next_cursor: found.length > a.limit! ? "more" : null };
  }
}

let daemon: Daemon;
let view: View;
let screen: { part?: Part; atEnd: boolean; went: (number | "end" | undefined)[]; pointed: number[]; missing?: number; elsewhere?: string; failed?: string };
/** In small steps: if a busy computer stops this process for a moment, the timers of the view still get their turn. */
const settle = async (ms = 25) => { for (let left = ms; left > 0; left -= 5) await new Promise((done) => setTimeout(done, 5)); };
const ids = () => screen.part?.messages.map((m) => m.id) ?? [];
const numbers = (from: number, to: number) => Array.from({ length: to - from + 1 }, (_, i) => from + i);

beforeEach(() => {
  daemon = new Daemon();
  screen = { atEnd: true, went: [], pointed: [] };
  view = new View(daemon.ask, {
    atEnd: () => screen.atEnd,
    show: (part, to) => { screen.part = part; screen.went.push(to); },
    point: (id) => screen.pointed.push(id),
    missing: (id) => { screen.missing = id; },
    elsewhere: (name) => { screen.elsewhere = name; },
    failed: (what) => { screen.failed = what; },
  }, 1);
});

test("a message that arrives during a catch-up does not hide the ones that were missed", async () => {
  daemon.post(100);
  view.go({ name: "one" });
  await settle();
  daemon.cut = true;
  daemon.post(3);
  daemon.cut = false;
  daemon.hold = () => !daemon.held.length;
  view.changed("other");
  await settle();
  daemon.post(1);
  view.changed("message");
  daemon.held[0]!.release();
  await settle();
  expect(ids().slice(-5)).toEqual(numbers(100, 104));
});

test("a connection that is cut again during a catch-up is no end of it", async () => {
  daemon.post(100);
  view.go({ name: "one" });
  await settle();
  daemon.post(55);
  daemon.hold = () => !daemon.held.length;
  view.changed("other");
  await settle();
  daemon.cut = true;
  daemon.held[0]!.release();
  await settle();
  expect(ids().at(-1)).toBe(100);
  daemon.cut = false;
  view.changed("other");
  daemon.post(1);
  view.changed("message");
  await settle();
  expect(ids()).toEqual(numbers(ids()[0]!, 156));
  expect(ids().length).toBeGreaterThanOrEqual(50);
});

test("an older link never takes over, in whatever order the answers come", async () => {
  daemon.post(400);
  daemon.hold = (op, a) => op === "message.view" && a.id === 175;
  view.go({ name: "one", message: 175 });
  await settle();
  view.go({ name: "one", message: 250 });
  await settle();
  daemon.held[0]!.release();
  await settle();
  expect(ids()).toContain(250);
  expect(ids()).not.toContain(175);
  expect(screen.went.filter((to) => to !== undefined)).toEqual([250]);
});

test("nobody waits for the answer to an address they left", async () => {
  daemon.post(60);
  daemon.post(5, "two");
  daemon.hold = (_, a) => (a as never as { channel: string }).channel === "one";
  view.go({ name: "one" });
  await settle();
  view.go({ name: "two" });
  await settle();
  expect(ids()).toEqual(numbers(61, 65));
  daemon.held[0]!.release();
  await settle();
  expect(ids()).toEqual(numbers(61, 65));
});

test("a link to a message on screen keeps what was loaded", async () => {
  daemon.post(200);
  view.go({ name: "one" });
  await settle();
  screen.atEnd = false;
  view.earlier();
  await settle();
  expect(ids()).toEqual(numbers(101, 200));
  view.go({ name: "one", message: 120 });
  await settle();
  expect(screen.pointed).toEqual([120]);
  expect(ids()).toEqual(numbers(101, 200));
});

test("somebody who reads back stays there, and sees that there is more", async () => {
  daemon.post(200);
  view.go({ name: "one" });
  await settle();
  screen.atEnd = false;
  daemon.post(3);
  view.changed("message");
  await settle();
  expect(ids()).toEqual(numbers(151, 203));
  expect(screen.went.at(-1)).toBeUndefined();
  daemon.post(120);
  view.changed("other");
  await settle();
  expect(ids()[0]).toBe(151);
  expect(ids()).toEqual(numbers(151, ids().at(-1)!));
  expect(screen.part!.later).toBe(true);
});

test("somebody who begins to read back during a request loses nothing", async () => {
  daemon.post(200);
  view.go({ name: "one" });
  await settle();
  daemon.post(20);
  daemon.hold = () => !daemon.held.length;
  view.changed("message");
  await settle();
  screen.atEnd = false;
  daemon.held[0]!.release();
  await settle();
  expect(ids()[0]).toBe(151);
});

test("a redacted text is not shown by an answer from before", async () => {
  daemon.post(60);
  view.go({ name: "one" });
  await settle();
  const seen: string[] = [];
  daemon.hold = () => !daemon.held.length;
  view.changed("message");
  await settle();
  daemon.redact(60);
  view.changed("other");
  screen.part = undefined;
  const { show } = (view as never as { screen: { show: (part: Part) => void } }).screen;
  (view as never as { screen: { show: (part: Part, to?: number) => void } }).screen.show = (part) => { seen.push(part.messages.at(-1)!.body); show(part); };
  daemon.held[0]!.release();
  await settle();
  expect(seen).toEqual([""]);
});

test("a link waits for the connection, and only the daemon says that a message is missing", async () => {
  daemon.post(100);
  daemon.cut = true;
  view.go({ name: "one", message: 40 });
  await settle();
  expect(screen.failed).toBe("target");
  expect(screen.missing).toBeUndefined();
  daemon.cut = false;
  view.changed("other");
  await settle();
  expect(screen.failed).toBeUndefined();
  expect(screen.went.at(-1)).toBe(40);
  view.go({ name: "one", message: 999 });
  await settle();
  expect(screen.missing).toBe(999);
  expect(ids().at(-1)).toBe(100);
});

test("a channel with a new name goes on, and a redaction reaches it", async () => {
  daemon.post(60);
  view.go({ name: "one" });
  await settle();
  view.known(1, "one");
  daemon.names[1] = "new";
  daemon.post(2, "new");
  view.changed("message");
  await settle();
  expect(ids().at(-1)).toBe(62);
  view.known(1, "new");
  daemon.redact(60);
  view.changed("other");
  await settle();
  expect(screen.part!.messages.find((m) => m.id === 60)!.body).toBe("");
  view.go({ name: "new", message: 5 });
  await settle();
  expect(screen.elsewhere).toBeUndefined();
  expect(screen.went.at(-1)).toBe(5);
});

test("one failure is tried again, and a second one is said", async () => {
  daemon.post(60);
  view.go({ name: "one" });
  await settle();
  const { ask } = daemon;
  let refuse = 1;
  (view as never as { ask: unknown }).ask = (op: string, args: object) => (refuse-- > 0 ? Promise.reject({ code: "INTERNAL" }) : ask(op, args));
  daemon.post(1);
  view.changed("message");
  await settle(40);
  expect(ids().at(-1)).toBe(61);
  expect(screen.failed).toBeUndefined();
  refuse = 2;
  daemon.post(1);
  view.changed("message");
  await settle(40);
  expect(screen.failed).toBe("changes");
  refuse = 2;
  view.earlier();
  await settle(40);
  expect(screen.failed).toBe("earlier");
  view.changed("other");
  await settle(40);
  expect(screen.failed).toBeUndefined();
  expect(ids()[0]).toBe(1);
});

test("at a link, somebody who scrolls up during a request is not pulled back", async () => {
  daemon.post(100);
  view.go({ name: "one", message: 100 });
  await settle();
  daemon.hold = () => !daemon.held.length;
  daemon.post(1);
  view.changed("message");
  await settle();
  screen.atEnd = false;
  daemon.held[0]!.release();
  await settle();
  expect(ids().at(-1)).toBe(101);
  expect(screen.went.at(-1)).toBeUndefined();
});

test("a message in another channel leads there", async () => {
  daemon.post(5);
  daemon.post(5, "two");
  view.go({ name: "one", message: 8 });
  await settle();
  expect(screen.elsewhere).toBe("two");
  expect(screen.part).toBeUndefined();
});

test("a busy channel is shown while it is busy, with one request at a time", async () => {
  daemon.post(100);
  view.go({ name: "one" });
  await settle();
  const shown = screen.went.length;
  const asked = daemon.calls.length;
  for (let i = 0; i < 40; i++) {
    daemon.post(1);
    view.changed("message");
    if (i % 10 === 9) await settle(3);
  }
  expect(screen.went.length).toBeGreaterThan(shown);
  await settle();
  expect(ids().at(-1)).toBe(140);
  expect(daemon.calls.length - asked).toBeLessThan(30);
});

test("an equal message keeps its object, so that it is not drawn again", async () => {
  daemon.post(10);
  view.go({ name: "one" });
  await settle();
  const before = screen.part!.messages;
  daemon.redact(3);
  view.changed("other");
  await settle();
  expect(screen.part!.messages[0]).toBe(before[0]!);
  expect(screen.part!.messages[2]).not.toBe(before[2]!);
});
