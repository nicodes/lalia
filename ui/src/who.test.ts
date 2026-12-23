import { expect, test } from "bun:test";
import { who } from "./who";

test("names, and how many are left out", () => {
  expect(who(["a"])).toBe("a");
  expect(who(["a", "b"], 2)).toBe("a and b");
  expect(who(["a", "b", "c"], 3)).toBe("a, b and c");
  expect(who(["a", "b"], 5)).toBe("a, b and 3 more");
  expect(who(["a"], 2)).toBe("a and 1 more");
});
