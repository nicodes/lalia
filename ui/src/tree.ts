/** Which agents the list on the left shows, in which order and how deep. */
import type { AgentState } from "./api";

export interface Node { username: string; state: AgentState; started_by: string | null; since: string | null }
export interface Row { depth: number; username: string }

const RANK: Record<AgentState, number> = { working: 0, waiting: 1, idle: 2, offline: 3 };
const byName = new Intl.Collator(undefined, { numeric: true }).compare;

/**
 * The tree as rows from top to bottom. Offline agents are only there if `offline` asks for them, after the others.
 * One that has an online agent below it always stays, and so does `open`, the agent whose page is open.
 */
export function arrange(agents: Node[], offline: boolean, open?: string): Row[] {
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

  /** Of an agent and everybody below it: whether somebody is online, whether it is shown, the best state, the last sign of life. */
  const sums = new Map<string, { here: boolean; shown: boolean; rank: number; last: string }>();
  const sum = (a: Node): void => {
    const here = a.state !== "offline";
    const all = { here, shown: here || offline || a.username === open, rank: RANK[a.state], last: a.since ?? "" };
    for (const child of below.get(a.username) ?? []) {
      sum(child);
      const its = sums.get(child.username)!;
      all.here ||= its.here;
      all.shown ||= its.shown;
      all.rank = Math.min(all.rank, its.rank);
      if (its.last > all.last) all.last = its.last;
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
      rows.push({ depth, username: a.username });
      add(a.username, depth + 1);
    };
    const sumOf = (a: Node) => sums.get(a.username)!;
    members.filter((a) => sumOf(a).here).forEach(put);
    members.filter((a) => !sumOf(a).here && sumOf(a).shown).forEach(put);
  };
  add("", 0);
  return rows;
}

/** The built-in channel is always on top. The others keep their order. */
export const builtInFirst = <T extends { built_in: boolean }>(channels: T[]) => channels.toSorted((a, b) => Number(b.built_in) - Number(a.built_in));
