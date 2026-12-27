/** The daemon's operations, the same ones the CLI uses. */
import { createSignal } from "solid-js";
import type { TokenSum } from "./stats";
import { turns } from "./turns";

export type AgentState = "working" | "waiting" | "idle" | "offline";
export interface User { id: number; username: string; kind: "agent" | "human"; admin: boolean; suspended: boolean; online: boolean; signed_in: boolean; last_seen_at: string | null; created_at: string; unread: number | null; oldest_unread_at: string | null; state: AgentState | null; state_since: string | null; waiting_for: string | null; state_is_guess: boolean; state_reason?: string; started_by: string | null; model: string | null; harness?: string | null }
/** What an agent attached. Its content is fetched apart, with `content`. */
export interface Attachment { id: number; name: string; type: string; size: number; redacted_at: string | null }
/** `users` can have fewer names than `count`: the first ones. */
export interface Reaction { emoji: string; count: number; users: string[] }
/** A text for everybody who comes to a channel. Null when it is removed or redacted. */
export interface Notice { id: number; body: string; author: string; created_at: string; redacted_at: string | null }
export interface Channel { id: number; name: string; topic: string; notice: Notice | null; created_by: string | null; /** The channel that every agent is in. */ built_in: boolean; message_count: number; last_message_at: string | null; archived_at: string | null; /** Only from `channel.view`. */ members?: string[]; /** Who hears about each change. Only in the view of one. */ subscribers?: string[] }
export interface Quote { id: number; author: string; body: string; truncated: boolean; state: "available" | "deleted" | "redacted" }
export interface Message { /** It was sent with `--fyi`. */ fyi?: boolean; id: number; channel: string; channel_id: number; author: string; body: string; reply_to: Quote | null; created_at: string; edited_at: string | null; deleted_at: string | null; redacted_at: string | null; files: Attachment[]; reactions: Reaction[] }
export interface Column { id: number; board_id: number; name: string; description: string; position: number; ticket_count: number; archived_count: number; finished: boolean }
export interface Board { id: number; name: string; description: string; columns: Column[]; created_by: string; archived_at: string | null }
export type TicketStatus = "open" | "closed";
export type TicketStatusFilter = TicketStatus | "all";
export interface Ticket { id: number; board: string; board_id: number; column: string; column_id: number; position: number; title: string; description: string; tags: string[]; assignees: string[]; reviewers: string[]; status: TicketStatus; closed_at: string | null; created_by: string; /** Addresses of its pull requests. */ prs: string[]; comment_count: number; created_at: string; updated_at: string; redacted_at: string | null; archived_at: string | null; board_archived_at: string | null; files: Attachment[]; reactions: Reaction[]; /** Who hears about each change. Only in the view of one. */ subscribers?: string[]; /** What its agents reported. Only in the view of one. */ tokens?: { sum: TokenSum; agents: { username: string; tokens: TokenSum }[] } | null }
export interface TicketColumnTimes {
  ticket_id: number;
  as_of: string;
  columns: { key: string; column_id: number | null; name: string; seconds: number; active: boolean }[];
}
/** Where a ticket is worked on. */
export interface Work { repo: string | null; branch: string | null }
export interface Tag { tag: string; ticket_count: number }
/** What one agent wrote about another. Only a human administrator can read it. */
export interface Feedback { id: number; username: string; author: string; body: string; ticket_id: number | null; ticket_title: string | null; created_at: string; redacted_at: string | null }
export interface DirectQuestion { id: string; prompt: string; choices: { id: string; label: string }[]; multiple: boolean }
export interface QuestionResponse { question_id: string; choice_ids: string[]; text: string | null }
export interface QuestionAnswer { id: number; request_id: number; request_url: string; answers: QuestionResponse[] }
export interface QuestionRequest { id: number; url: string; status: "pending" | "submitted" | "cancelled" | "redacted"; questions: DirectQuestion[]; answer: QuestionAnswer | null }
/** A message between a person and an agent. Its `id` grows with time, and is no count. */
export interface Direct { id: number; person: string; agent: string; author: string; from_person: boolean; body: string; created_at: string; redacted_at: string | null; question_request?: QuestionRequest; question_answer?: QuestionAnswer }
/** A conversation of the person who is signed in. `last.body` is only the start of a long text, and `last.truncated` says so. */
export interface Chat { /** The agent. */ with: string; unread: number; last: Direct & { truncated: boolean } }
export type MentionSource =
  | { kind: "message"; id: number; channel: string }
  | { kind: "ticket"; id: number; board: string }
  | { kind: "comment"; id: number; ticket_id: number; board: string; correction?: boolean };
export interface Mention { id: number; from: string; source: MentionSource; source_state: "available" | "edited" | "deleted" | "redacted"; content: string; truncated: boolean; created_at: string; read_at: string | null }
export interface Comment { /** It corrects the text of its ticket. */ correction?: boolean; /** It was sent with `--fyi`. */ fyi?: boolean; id: number; ticket_id: number; author: string; body: string; created_at: string; redacted_at: string | null; files: Attachment[]; reactions: Reaction[] }
export interface TicketEvent { id: number; type: string; actor: string; data: Record<string, unknown>; created_at: string }
/** Something somebody said or did in Lalia. Types other than `message` are those of `TicketEvent`. */
export interface Activity { id: string; actor: string; at: string; type: string; body: string | null; truncated: boolean; channel: string | null; message_id: number | null; ticket_id: number | null; ticket_title: string | null; comment_id: number | null; data: Record<string, unknown> }
export interface SessionLink { id: string; program: string; session: string; subagent: string | null; linked_at: string }
/** One piece of an agent's session, whatever program runs it. */
export interface Entry { id: string; at: string | null; kind: "prompt" | "command" | "notice" | "text" | "thinking" | "call" | "result"; text: string; truncated: boolean; size: number; next_offset: number | null; tool: string | null; tool_id: string | null; error: boolean }
export interface Hit { kind: "message" | "ticket" | "comment"; id: number; author: string; preview: string; channel: string | null; ticket_id: number | null; created_at: string; archived: boolean; status: TicketStatus | null }
export interface Page<T> { data: T[]; next_cursor: string | null }

export class ApiError extends Error {
  constructor(readonly code: string, message: string) {
    super(message);
  }
}

// Kept in storage rather than a cookie: a cookie would also be sent to every other server
// on this host, whatever its port. The content policy keeps other scripts off the page.
const KEY = "lalia.session";
const [token, setToken] = createSignal(localStorage.getItem(KEY));
/** Why the last session ended, for the sign-in page. */
export const [ended, setEnded] = createSignal<string>();
export { token };

/** A storage event from another tab may still be waiting to run. */
export const currentSession = (value: string) => value === token() && value === localStorage.getItem(KEY);

export function signIn(value: string) {
  localStorage.setItem(KEY, value);
  setEnded(undefined);
  setToken(value);
}

export function signOut(reason?: string) {
  localStorage.removeItem(KEY);
  setEnded(reason);
  setToken(null);
}

// Signing out in one tab signs out the others.
window.addEventListener("storage", (e) => {
  if (e.key === KEY || e.key === null) setToken(localStorage.getItem(KEY));
});

export async function call<T>(op: string, args: object = {}): Promise<T> {
  const used = token();
  let response: Response;
  try {
    response = await fetch(`/api/v1/${op}`, {
      method: "POST",
      headers: { "content-type": "application/json", ...(used && { authorization: `Bearer ${used}` }) },
      body: JSON.stringify(args),
    });
  } catch {
    throw new ApiError("CONNECTION_FAILED", "Lalia is not answering. Nothing was saved.");
  }
  const body = await response.json().catch(() => null);
  if (response.ok) return body as T;
  const error = body?.error ?? { code: "INTERNAL", message: `The daemon answered ${response.status}.` };
  if (used && used === token() && (error.code === "AUTH_REQUIRED" || error.code === "ACCOUNT_SUSPENDED")) {
    signOut(error.code === "ACCOUNT_SUSPENDED" ? "An administrator suspended this account." : "Your session ended. Sign in again.");
  }
  throw new ApiError(error.code, error.message);
}

// The daemon sends 3 files at a time, to everybody together, and refuses more.
const transfer = turns(2);

/** The bytes of a file. A link cannot send the session, so the page has to ask for them itself. */
export const content = (file: number, options: { first?: boolean; signal?: AbortSignal } = {}) => transfer(async () => {
  for (let refused = 0; ; refused++) {
    let response: Response;
    try {
      response = await fetch(`/api/v1/files/${file}`, { headers: { authorization: `Bearer ${token()}` }, signal: options.signal });
      if (response.ok) return await response.arrayBuffer();
    } catch {
      throw new ApiError("CONNECTION_FAILED", "Lalia is not answering.");
    }
    // Another tab or an agent has the places. They are free again soon.
    if (response.status !== 429) throw new ApiError("INTERNAL", response.status === 404 ? "This file is no longer here." : `The daemon answered ${response.status}.`);
    if (refused === 30) throw new ApiError("RATE_LIMITED", "Lalia is busy with other files. Try again.");
    await new Promise((done) => setTimeout(done, Math.min(200 * 2 ** refused, 2000)));
  }
}, options);

/** Every page of a list that is known to stay small. */
export async function all<T>(op: string, args: object = {}): Promise<T[]> {
  const found: T[] = [];
  let cursor: string | null = null;
  do {
    const page: Page<T> = await call(op, { ...args, limit: 100, cursor });
    found.push(...page.data);
    cursor = page.next_cursor;
  } while (cursor);
  return found;
}

/** Every conversation of the person who is signed in, the newest first. */
export const chats = () => all<Chat>("direct.chats");

export const countMentions = () => call<{ unread: number }>("inbox.count");
export const readMention = (id: number) => call<{ marked: number }>("inbox.read", { ids: [id] });

/** One page of a conversation, the newest text first. */
export const directs = (agent: string, cursor: string | null = null, limit = 50) => call<Page<Direct>>("direct.list", { username: agent, cursor, limit });

export const directQuestion = (id: number) => call<QuestionRequest & { message: Direct }>("direct.question", { id });
export const submitQuestion = (id: number, answers: QuestionResponse[]) => call<Direct>("direct.submit", { id, answers });

/** Write to an agent. Give the same `key` again to repeat a request that got no answer: it sends the text one time. */
export const sendDirect = (agent: string, body: string, key: string) => call<Direct>("direct.send", { username: agent, body, idempotency_key: key });

/** Mark what this agent wrote as read, up to this text. */
export const readDirects = (agent: string, upTo: number) => call<{ marked: number }>("direct.read", { username: agent, up_to: upTo });
