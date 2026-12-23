/** Which agents the list on the left shows, in which order and how deep. */
import type { AgentState } from "./api";

export interface Node { username: string; state: AgentState; started_by: string | null; since: string | null }
export type Row =
  | { key: string; depth: number; username: string }
  /** Stands for the offline agents below `under`, which it hides until somebody opens it. */
  | { key: string; depth: number; under: string; count: number; open: boolean; hides: string[] };

const RANK: Record<AgentState, number> = { working: 0, waiting: 1, idle: 2, offline: 3 };
const byName = new Intl.Collator(undefined, { numeric: true }).compare;

/**
 * The tree as rows from top to bottom. An offline agent is hidden behind a line that counts it,
 * unless one of the agents below it is still there. `opened` has the parents whose line is open,
 * with "" for the top level.
 */
export function arrange(agents: Node[], opened: ReadonlySet<string>): Row[] {
  const known = new Map(agents.map((a) => [a.username, a]));
  const parent = (a: Node) => {
    // A circle cannot happen, but it would hide everybody in it, so it counts as no parent.
    const seen = new Set([a.username]);
    for (let up = a.started_by; up && known.has(up); up = known.get(up)!.started_by) {
      if (seen.has(up)) return "";
      seen.add(up);
    }
    return a.started_by && known.has(a.started_by) ? a.started_by : "";
  };
  const below = new Map<string, Node[]>();
  for (const a of agents) below.set(parent(a), [...(below.get(parent(a)) ?? []), a]);

  /** Of an agent and everybody below it: who is there, the best state, the last sign of life. */
  const sums = new Map<string, { here: boolean; rank: number; last: string; names: string[] }>();
  const sum = (a: Node): void => {
    const all = { here: a.state !== "offline", rank: RANK[a.state], last: a.since ?? "", names: [a.username] };
    for (const child of below.get(a.username) ?? []) {
      sum(child);
      const its = sums.get(child.username)!;
      all.here ||= its.here;
      all.rank = Math.min(all.rank, its.rank);
      if (its.last > all.last) all.last = its.last;
      all.names.push(...its.names);
    }
    sums.set(a.username, all);
  };
  for (const root of below.get("") ?? []) sum(root);

  // Whoever works is active now, so these keep an order that does not change with each thing they do.
  const recent = (a: Node, b: Node) => {
    const [x, y] = [sums.get(a.username)!, sums.get(b.username)!];
    const [busy, too] = [x.rank === 0, y.rank === 0];
    return Number(too) - Number(busy) || (busy ? 0 : y.last.localeCompare(x.last)) || byName(a.username, b.username);
  };
  const byState = (a: Node, b: Node) => RANK[a.state] - RANK[b.state] || byName(a.username, b.username);

  const rows: Row[] = [];
  const add = (under: string, depth: number) => {
    const members = (below.get(under) ?? []).toSorted(under ? byState : recent);
    const put = (a: Node) => {
      rows.push({ key: `agent ${a.username}`, depth, username: a.username });
      add(a.username, depth + 1);
    };
    members.filter((a) => sums.get(a.username)!.here).forEach(put);
    const gone = members.filter((a) => !sums.get(a.username)!.here);
    if (!gone.length) return;
    const open = opened.has(under);
    rows.push({ key: `offline ${under}`, depth, under, count: gone.length, open, hides: open ? [] : gone.flatMap((a) => sums.get(a.username)!.names) });
    if (open) gone.forEach(put);
  };
  add("", 0);
  return rows;
}
