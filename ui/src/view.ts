/**
 * What is on screen of a channel. The daemon has the truth and a request is cheap, so there is one
 * loader and one rule: a change only marks the view as old, and then the view is asked for again.
 * One request counts at a time, and its answer replaces the whole part on screen.
 */
import type { Message, Page } from "./api";

export const PAGE = 50;

/** Messages without a gap between them, and whether the channel has more before or after them. */
export interface Part { messages: Message[]; earlier: boolean; later: boolean }
export interface Target { name: string; message?: number }
/** What did not load: the target, the page before the first message, or changes to what is on screen. */
export type Failed = "target" | "earlier" | "changes";

export interface Screen {
  /** Whether the reader is at the end of what is shown, and so follows the channel. */
  atEnd(): boolean;
  /** Show this. `to` is where to go: to a message, to the end, or nowhere, so that the reader does not move. */
  show(part: Part | undefined, to?: number | "end"): void;
  /** The message of the target is already shown. */
  point(message: number): void;
  missing(message: number): void;
  /** The message is in another channel, or its channel has a new name. */
  elsewhere(name: string, message: number): void;
  /** Something did not load, or, without a word, all did. It is asked for again after the next change. */
  failed(what?: Failed): void;
}

type Ask = <T>(op: string, args: object) => Promise<T>;
type Answer = Part & { to?: number | "end"; missing?: number; elsewhere?: string; following?: boolean };

const GONE = new Set(["NOT_FOUND", "INVALID_INPUT"]);
/** The same message keeps its object, so that only what differs is drawn again. */
const keep = (before: Message[], after: Message[]) => {
  const known = new Map(before.map((m) => [m.id, m]));
  return after.map((m) => { const old = known.get(m.id); return old && JSON.stringify(old) === JSON.stringify(m) ? old : m; });
};

export class View {
  part: Part | undefined;
  private target: Target | undefined;
  /** The channel is asked for by ID as soon as that is known, because its name can change. */
  private id: number | undefined;
  /** What the next request is for: the target, or what is on screen already. */
  private arrived = false;
  /** The reader asked for the page before the first message. */
  private back = false;
  private old = false;
  private busy = false;
  /** Raised to give up the request that is on its way: nobody waits for its answer, and it is never shown. */
  private turn = 0;

  /** `pause` is the least time between two requests that new messages cause, in milliseconds. */
  constructor(private ask: Ask, private screen: Screen, private pause = 100) {}

  /** Go to the end of a channel, or to one of its messages. */
  go(target: Target) {
    if (this.target?.name !== target.name) {
      this.id = undefined;
      this.screen.show(this.part = undefined);
    }
    this.target = target;
    this.back = false;
    this.screen.failed();
    this.arrived = !!target.message && !!this.part?.messages.some((m) => m.id === target.message);
    if (this.arrived) this.screen.point(target.message!);
    void this.again();
  }

  /** The channel of the target has this ID, and this name now. */
  known(id: number, name: string) {
    this.id = id;
    if (this.target) this.target = { ...this.target, name };
  }

  earlier() {
    this.back = true;
    void this.again();
  }

  /** Something changed. A new message can wait for the next answer; for all else, one on its way is too old to show. */
  changed(what: "message" | "other") {
    void this.again(what === "other");
  }

  private async again(discard = true) {
    this.old = true;
    if (discard) {
      this.turn++;
      this.busy = false;
    }
    if (this.busy || !this.target) return;
    this.busy = true;
    const turn = this.turn;
    let failures = 0;
    while (this.old) {
      this.old = false;
      const answer = await this.read(this.target).catch(() => undefined);
      if (turn !== this.turn) return;
      if (!answer) {
        // One more try, and then the next change asks again. The daemon says "hello" when it is back.
        const what = !this.arrived ? "target" : this.back ? "earlier" : "changes";
        if (++failures > 1 || what !== "changes") this.screen.failed(what);
        if (failures > 1) break;
        await new Promise((done) => setTimeout(done, this.pause * 10));
        if (turn !== this.turn) return;
        this.old = true;
        continue;
      }
      failures = 0;
      // Somebody who began to read back must not lose what is in front of them.
      if (answer.following && this.arrived && !this.screen.atEnd()) { this.old = true; continue; }
      this.put(answer);
      if (this.old) await new Promise((done) => setTimeout(done, this.pause));
      if (turn !== this.turn) return;
    }
    this.busy = false;
  }

  private put(answer: Answer) {
    if (answer.elsewhere) return this.screen.elsewhere(answer.elsewhere, this.target!.message!);
    if (answer.missing) {
      this.target = { name: this.target!.name };
      this.screen.missing(answer.missing);
    }
    this.arrived = true;
    this.back = false;
    this.screen.failed();
    this.part = { messages: keep(this.part?.messages ?? [], answer.messages), earlier: answer.earlier, later: answer.later };
    this.screen.show(this.part, answer.to);
  }

  private async read(target: Target): Promise<Answer> {
    const { part, back } = this;
    if (!this.arrived && target.message) return this.around(target.name, target.message);
    if (!this.arrived || !part?.messages.length) return { ...await this.newest(target.name, PAGE), to: "end" };
    // A linked message stays loaded, also if many new ones come. Without a link, the newest are what counts.
    const end = this.screen.atEnd() && !part.later;
    if (end && !back && !target.message) return { ...await this.newest(target.name, part.messages.length), to: "end", following: true };
    const same = await this.same(target.name, part, back);
    return end && !back && !same.later ? { ...same, to: "end", following: true } : same;
  }

  private list = (channel: string, args: object) => this.ask<Page<Message>>("message.list", { channel: this.id ? String(this.id) : channel, limit: PAGE, full: true, ...args });

  private async newest(name: string, count: number): Promise<Part> {
    const messages: Message[] = [];
    for (;;) {
      const page = await this.list(name, messages.length ? { before: messages.at(-1)!.id } : {});
      messages.push(...page.data);
      if (!page.next_cursor || messages.length >= count) return { messages: messages.reverse(), earlier: !!page.next_cursor, later: false };
    }
  }

  private async around(name: string, id: number): Promise<Answer> {
    const found = await this.ask<Message>("message.view", { id }).catch((e: { code?: string }) => {
      if (GONE.has(e.code ?? "")) return undefined;
      throw e;
    });
    if (!found) return { ...await this.newest(name, PAGE), to: "end", missing: id };
    if (this.id ? found.channel_id !== this.id : found.channel !== name) return { messages: [], earlier: false, later: false, elsewhere: found.channel };
    const before = await this.list(name, { before: id + 1 });
    const after = await this.list(name, { after: id, order: "asc" });
    return { messages: [...before.data.reverse(), ...after.data], earlier: !!before.next_cursor, later: !!after.next_cursor, to: id };
  }

  /** The same messages again, with the page before them if the reader asked for it, and with the next page if the end was in it. */
  private async same(name: string, part: Part, back: boolean): Promise<Part> {
    const last = part.messages.at(-1)!.id;
    let first = part.messages[0]!.id;
    let earlier = part.earlier;
    if (back) {
      const page = await this.list(name, { before: first });
      first = page.data.at(-1)?.id ?? first;
      earlier = !!page.next_cursor;
    }
    const messages: Message[] = [];
    let end = first - 1;
    let more = true;
    for (let extra = part.later ? 0 : 1; more && (end < last || extra-- > 0);) {
      const page = await this.list(name, { ...(end > 0 ? { after: end } : {}), order: "asc" });
      messages.push(...page.data);
      end = page.data.at(-1)?.id ?? last;
      more = !!page.next_cursor;
    }
    if (!part.later) return { messages, earlier, later: more };
    const kept = messages.filter((m) => m.id <= last);
    return { messages: kept, earlier, later: more || kept.length < messages.length };
  }
}
