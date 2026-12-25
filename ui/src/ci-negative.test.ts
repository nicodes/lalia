import { expect, test } from "bun:test";

test("CI proof: an intentionally broken assertion fails", () => {
  expect(1).toBe(2);
});
