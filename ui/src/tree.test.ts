import { expect, test } from "bun:test";
import type { AgentState } from "./api";
import { arrange, builtInFirst, type Node } from "./tree";

const agent = (username: string, state: AgentState, started_by: string | null = null, since: string | null = null): Node => ({ username, state, started_by, since });
/** The rows as an outline, which is what a reader sees. */
const outline = (agents: Node[], offline = false, open?: string) => arrange(agents, offline, open).map((r) => "  ".repeat(r.depth) + r.username);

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

test("offline agents are there when asked for, after the others", () => {
  const agents = [agent("a", "offline", "lead"), agent("lead", "idle"), agent("x", "idle", "lead"), agent("y", "offline", "lead"), agent("z", "offline", "y"), agent("gone", "offline", null, "2026-01-09")];
  expect(outline(agents)).toEqual(["lead", "  x"]);
  expect(outline(agents, true)).toEqual(["lead", "  x", "  a", "  y", "    z", "gone"]);
});

test("the agent of the open page is there, with those above it", () => {
  const agents = [agent("lead", "idle"), agent("y", "offline", "lead"), agent("z", "offline", "y"), agent("gone", "offline")];
  expect(outline(agents, false, "z")).toEqual(["lead", "  y", "    z"]);
  expect(outline(agents, false, "gone")).toEqual(["lead", "gone"]);
  expect(outline([agent("gone", "offline")], false)).toEqual([]);
});

test("an offline parent stays while somebody below it is there", () => {
  expect(outline([agent("lead", "offline"), agent("mid", "offline", "lead"), agent("leaf", "idle", "mid")])).toEqual(["lead", "  mid", "    leaf"]);
});

test("nobody gets lost when a parent is unknown or the links make a circle", () => {
  expect(outline([agent("a", "idle", "nobody"), agent("b", "idle", "c"), agent("c", "idle", "b"), agent("d", "idle", "d")]).toSorted()).toEqual(["a", "b", "c", "d"]);
  // Somebody below a circle, and a circle that is offline.
  expect(outline([agent("b", "idle", "c"), agent("c", "idle", "b"), agent("e", "working", "b")]).toSorted()).toEqual(["b", "c", "e"]);
  expect(outline([agent("b", "offline", "c"), agent("c", "offline", "b")], true)).toEqual(["b", "c"]);
});

test("the built-in channel is on top by its mark, and the others keep their order", () => {
  const channels = [{ name: "zulu", built_in: false }, { name: "global", built_in: false }, { name: "general", built_in: true }, { name: "alpha", built_in: false }];
  expect(builtInFirst(channels).map((c) => c.name)).toEqual(["general", "zulu", "global", "alpha"]);
  expect(builtInFirst([{ name: "alpha", built_in: false }, { name: "general", built_in: false }]).map((c) => c.name)).toEqual(["alpha", "general"]);
});
