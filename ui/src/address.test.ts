import { expect, test } from "bun:test";
import { short, shorts } from "./address";

test("a pull request is short if its address has a usual form", () => {
  expect(short("https://github.com/example/harbour/pull/12")).toBe("harbour #12");
  expect(short("https://github.com/example/harbour/pull/12/files#diff-1")).toBe("harbour #12");
  expect(short("https://gitlab.example/group/part/harbour/-/merge_requests/7")).toBe("harbour #7");
  expect(short("https://git.example/changes/abc")).toBe("git.example/changes/abc");
});

test("two addresses never look the same", () => {
  const at = "https://github.com/example/harbour/pull/12";
  expect(shorts([at, "https://github.com/example/harbour/pull/13"])).toEqual(["harbour #12", "harbour #13"]);
  expect(shorts([at, "https://github.com/other/harbour/pull/12", "https://git.example/a/lamp/pulls/1"])).toEqual(["example/harbour #12", "other/harbour #12", "lamp #1"]);
  expect(shorts([at, "https://git.example/example/harbour/pulls/12"])).toEqual(["github.com/example/harbour #12", "git.example/example/harbour #12"]);
  expect(shorts(["https://git.example/changes/1"])).toEqual(["git.example/changes/1"]);
});
