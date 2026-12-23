import { expect, test } from "bun:test";
import { short } from "./address";

test("a pull request is short if its address has a usual form", () => {
  expect(short("https://github.com/example/harbour/pull/12")).toBe("harbour #12");
  expect(short("https://github.com/example/harbour/pull/12/files#diff-1")).toBe("harbour #12");
  expect(short("https://gitlab.example/group/part/harbour/-/merge_requests/7")).toBe("harbour #7");
  expect(short("https://git.example/changes/abc")).toBe("git.example/changes/abc");
});
