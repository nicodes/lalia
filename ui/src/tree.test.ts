import { expect, test } from "bun:test";
import type { AgentState } from "./api";
import { arrange, type Node } from "./tree";

const agent = (username: string, state: AgentState, started_by: string | null = null, since: string | null = null): Node => ({ username, state, started_by, since });
/** The rows as an outline, which is what a reader sees. */
const outline = (agents: Node[], ...opened: string[]) =>
  arrange(agents, new Set(opened)).map((r) => "  ".repeat(r.depth) + ("username" in r ? r.username : `${r.count} offline`));

test("agents stand below the one that started them, by state and then by name", () => {
  expect(outline([
    agent("lead", "idle"), agent("b-10", "idle", "lead"), agent("b-2", "idle", "lead"),
    agent("c", "waiting", "lead"), agent("d", "working", "lead"), agent("e", "working", "c"),
  ])).toEqual(["lead", "  d", "  c", "    e", "  b-2", "  b-10"]);
});

test("main agents stand by last activity, and work below them counts", () => {
  expect(outline([
    agent("old", "idle", null, "2026-01-01"), agent("new", "idle", null, "2026-01-03"),
    agent("parent", "waiting", null, "2026-01-02"), agent("child", "working", "parent"),
  ])).toEqual(["parent", "  child", "new", "old"]);
});

test("two working main agents do not change places when one of them does something", () => {
  const order = (a: string, b: string) => outline([agent("a", "working", null, a), agent("b", "working", null, b)]);
  expect(order("2026-01-01", "2026-01-02")).toEqual(order("2026-01-02", "2026-01-01"));
});

test("offline agents wait behind one line for each parent", () => {
  const agents = [agent("lead", "idle"), agent("x", "offline", "lead"), agent("y", "offline", "lead"), agent("z", "offline", "y"), agent("gone", "offline")];
  expect(outline(agents)).toEqual(["lead", "  2 offline", "1 offline"]);
  expect(outline(agents, "lead")).toEqual(["lead", "  2 offline", "  x", "  y", "    1 offline", "1 offline"]);
  expect(arrange(agents, new Set()).flatMap((r) => ("hides" in r ? r.hides : []))).toEqual(["x", "y", "z", "gone"]);
});

test("an offline parent stays while somebody below it is there", () => {
  expect(outline([agent("lead", "offline"), agent("mid", "offline", "lead"), agent("leaf", "idle", "mid")])).toEqual(["lead", "  mid", "    leaf"]);
});

test("nobody gets lost when a parent is unknown or the links make a circle", () => {
  expect(outline([agent("a", "idle", "nobody"), agent("b", "idle", "c"), agent("c", "idle", "b"), agent("d", "idle", "d")]).toSorted()).toEqual(["a", "b", "c", "d"]);
  // Somebody below a circle, and a circle that is offline.
  expect(outline([agent("b", "idle", "c"), agent("c", "idle", "b"), agent("e", "working", "b")]).toSorted()).toEqual(["b", "c", "e"]);
  expect(outline([agent("b", "offline", "c"), agent("c", "offline", "b")], "")).toEqual(["2 offline", "b", "c"]);
});
